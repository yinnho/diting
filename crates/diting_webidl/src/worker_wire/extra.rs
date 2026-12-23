//! Cross-Isolate encoding & decoding helpers for `SharedArrayBuffer`,
//! `WebAssembly.Module`, `CryptoKey`, and `ImageBitmap` RGBA pixels.
//! Split out of `encode.rs` / `decode.rs` to stay well under the god-file cap.

use std::sync::Arc;
use v8::Local;

use super::{get_ctor, throw_range_err, TypedArrayKind, WireNode, WireVal};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, priv_get, priv_set, prop_bool, prop_obj, prop_str_lossy, set_prop_str,
    webidl_cb,
};
use crate::webidl::crypto::crypto_keys::{key_material, key_usages_vec, make_key};
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::streams::message_port;
use crate::webidl::worker::clone_helpers::{sc_intrinsic_fn, PRIV_IB_DETACHED, PRIV_OC_DETACHED};
use crate::worker_bridge::CrossThreadPortEndpoint;

#[derive(Default)]
pub(super) struct ParsedTransfers<'s> {
    pub abs: Vec<Local<'s, v8::ArrayBuffer>>,
    pub ports: Vec<Local<'s, v8::Object>>,
    pub image_bitmaps: Vec<Local<'s, v8::Object>>,
    pub offscreen_canvases: Vec<Local<'s, v8::Object>>,
    pub readable_streams: Vec<Local<'s, v8::Object>>,
}

pub(super) fn parse_transfer_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    raw_opt: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
    allow_in_realm_streams: bool,
    forbid_ports: &[Local<'_, v8::Object>],
    api: &str,
) -> Option<ParsedTransfers<'s>> {
    let Some(raw) = raw_opt.filter(|v| !v.is_null_or_undefined()) else {
        return Some(ParsedTransfers::default());
    };
    let Ok(obj) = Local::<v8::Object>::try_from(raw) else {
        throw_type_error(
            scope,
            &format!("Failed to execute '{api}': Second argument is not an object."),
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
        if tv.is_undefined() || (allow_seq && tv.is_null()) {
            return Some(ParsedTransfers::default());
        }
        tv
    };
    let Ok(seq_obj) = Local::<v8::Object>::try_from(seq_val) else {
        throw_type_error(
            scope,
            &format!("Failed to execute '{api}': transfer list is not iterable."),
        );
        return None;
    };
    let Some(iter_fn) = seq_obj
        .get(scope, iter_sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        throw_type_error(
            scope,
            &format!("Failed to execute '{api}': transfer list is not iterable."),
        );
        return None;
    };
    let iter_obj = iter_fn
        .call(scope, seq_obj.into(), &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mp_ctor = get_ctor(scope, global, "MessagePort");
    let ib_ctor = get_ctor(scope, global, "ImageBitmap");
    let oc_ctor = get_ctor(scope, global, "OffscreenCanvas");
    let rs_ctor = allow_in_realm_streams
        .then(|| get_ctor(scope, global, "ReadableStream"))
        .flatten();
    let seen_tx = v8::Set::new(scope);
    let mut tx = ParsedTransfers::default();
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
            throw_range_err(
                scope,
                &format!("Failed to execute '{api}': Transfer list exceeds maximum length."),
            );
            return None;
        }
        let item = get_prop(scope, step, "value")?;
        if !item.is_object() || item.is_null() {
            throw_type_error(
                scope,
                &format!("Failed to execute '{api}': Transfer list item is not an object."),
            );
            return None;
        }
        if seen_tx.has(scope, item).unwrap_or(false) {
            throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute '{api}': Transfer list contains duplicate transferable."
                ),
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
                        &format!(
                            "Failed to execute '{api}': ArrayBuffer in transfer list is already detached."
                        ),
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
                    if forbid_ports.iter().any(|fp| fp.strict_equals(item)) {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'postMessage' on 'MessagePort': Port at index cannot be transferred.",
                            "DataCloneError",
                        );
                        return None;
                    }
                    if message_port::is_port_neutered(scope, global, po) {
                        throw_dom_exception(
                            scope,
                            &format!(
                                "Failed to execute '{api}': MessagePort in transfer list is already detached."
                            ),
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
                if let Some(ibo) = as_obj(item) {
                    if crate::webidl::core::v8_util::get_priv_bool(scope, ibo, PRIV_IB_DETACHED) {
                        throw_dom_exception(
                            scope,
                            &format!(
                                "Failed to execute '{api}': ImageBitmap in transfer list is already detached."
                            ),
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
                if let Some(oco) = as_obj(item) {
                    let has_ctx =
                        get_prop(scope, oco, "_ctx").is_some_and(|v| !v.is_null_or_undefined());
                    if crate::webidl::core::v8_util::get_priv_bool(scope, oco, PRIV_OC_DETACHED)
                        || has_ctx
                    {
                        throw_dom_exception(
                            scope,
                            &format!(
                                "Failed to execute '{api}': OffscreenCanvas in transfer list cannot be transferred."
                            ),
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
                if let Some(rso) = as_obj(item) {
                    if prop_bool(scope, rso, "locked") {
                        throw_dom_exception(
                            scope,
                            &format!(
                                "Failed to execute '{api}': ReadableStream in transfer list is locked."
                            ),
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
            &format!("Failed to execute '{api}': Value in transfer list is not transferable."),
            "DataCloneError",
        );
        return None;
    }
    Some(tx)
}

/// Encode a `SharedArrayBuffer` for `CrossIsolate` mode (requires COI).
pub(super) fn encode_cross_isolate_sab(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sab: Local<'_, v8::SharedArrayBuffer>,
    api: &str,
) -> Result<WireNode, ()> {
    if !prop_bool(scope, global, "crossOriginIsolated") {
        throw_dom_exception(
            scope,
            &format!(
                "Failed to execute '{api}': SharedArrayBuffer cannot be cloned without cross-origin isolation."
            ),
            "DataCloneError",
        );
        return Err(());
    }
    Ok(WireNode::SharedArrayBuffer(sab.get_backing_store()))
}

pub(super) type CrossIsolateSabView<'s> = (
    Local<'s, v8::SharedArrayBuffer>,
    bool,
    TypedArrayKind,
    usize,
    usize,
);

/// Inspect a `SharedArrayBuffer`-backed view for `CrossIsolate` encoding.
pub(super) fn extract_cross_isolate_sab_view<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
    obj: Local<'s, v8::Object>,
    view: Local<'s, v8::ArrayBufferView>,
    api: &str,
) -> Result<Option<CrossIsolateSabView<'s>>, ()> {
    let Some(sab) = get_prop(scope, obj, "buffer")
        .and_then(|v| Local::<v8::SharedArrayBuffer>::try_from(v).ok())
    else {
        return Ok(None);
    };
    if !prop_bool(scope, global, "crossOriginIsolated") {
        throw_dom_exception(
            scope,
            &format!(
                "Failed to execute '{api}': SharedArrayBuffer transfer requires cross-origin isolation."
            ),
            "DataCloneError",
        );
        return Err(());
    }
    let is_dv = val.is_data_view();
    let kind = if val.is_int8_array() {
        TypedArrayKind::Int8
    } else if val.is_uint8_clamped_array() {
        TypedArrayKind::Uint8Clamped
    } else if val.is_int16_array() {
        TypedArrayKind::Int16
    } else if val.is_uint16_array() {
        TypedArrayKind::Uint16
    } else if val.is_int32_array() {
        TypedArrayKind::Int32
    } else if val.is_uint32_array() {
        TypedArrayKind::Uint32
    } else if val.is_float16_array() {
        TypedArrayKind::Float16
    } else if val.is_float32_array() {
        TypedArrayKind::Float32
    } else if val.is_float64_array() {
        TypedArrayKind::Float64
    } else if val.is_big_int64_array() {
        TypedArrayKind::BigInt64
    } else if val.is_big_uint64_array() {
        TypedArrayKind::BigUint64
    } else {
        TypedArrayKind::Uint8
    };
    Ok(Some((
        sab,
        is_dv,
        kind,
        view.byte_offset(),
        view.byte_length(),
    )))
}

/// Extract optional RGBA backing bytes from an `ImageBitmap`.
pub(super) fn read_image_bitmap_rgba(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Arc<[u8]>> {
    let raw = priv_get(scope, obj, b"diting#ib_rgba").filter(|v| v.is_uint8_array())?;
    let bytes = crate::webidl::fetch::fetch_helpers::read_bytes_from_val(scope, raw);
    if bytes.is_empty() {
        None
    } else {
        Some(bytes.into())
    }
}

/// Attach decoded RGBA bytes back onto a freshly minted `ImageBitmap`.
pub(super) fn attach_image_bitmap_rgba(
    scope: &mut v8::PinScope<'_, '_>,
    bmp: Local<'_, v8::Object>,
    rgba: Option<&Arc<[u8]>>,
) {
    if let Some(bytes) = rgba {
        let u8a = crate::webidl::fetch::fetch_helpers::vec_to_u8_array(scope, bytes);
        priv_set(scope, bmp, b"diting#ib_rgba", u8a.into());
    }
}

/// Try encoding a `WebAssembly.Module` or `CryptoKey` for `CrossIsolate` wire
/// transport. Returns `Ok(Some(WireNode))` when matched.
pub(super) fn try_encode_wasm_or_cryptokey(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    obj: Local<'_, v8::Object>,
) -> Option<WireNode> {
    if val.is_wasm_module_object() {
        return Some(WireNode::WasmModule);
    }
    let sym_tag = v8::Symbol::get_to_string_tag(scope);
    let is_ck = obj
        .get(scope, sym_tag.into())
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "CryptoKey");
    if !is_ck {
        return None;
    }
    let mat = key_material(scope, global, val).ok()?;
    let mat_bytes = crate::webidl::fetch::fetch_helpers::read_bytes_from_val(scope, mat);
    let key_type = prop_str_lossy(scope, obj, "type").unwrap_or_default();
    let extractable = prop_bool(scope, obj, "extractable");
    let alg = get_prop(scope, obj, "algorithm").unwrap_or_else(|| v8::undefined(scope).into());
    let algorithm_json = v8::json::stringify(scope, alg)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "{}".to_string());
    let usages = key_usages_vec(scope, obj);
    Some(WireNode::CryptoKey {
        key_type,
        extractable,
        algorithm_json,
        usages,
        material: mat_bytes.into(),
    })
}

/// Decode a `WireNode::CryptoKey` in a target realm. Per WebCrypto §13 / HTML
/// `[SecureContext]`, deserializing a `CryptoKey` in an insecure context MUST
/// fail deserialization (triggering `messageerror`).
pub(super) fn decode_crypto_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key_type: &str,
    extractable: bool,
    algorithm_json: &str,
    usages: &[String],
    material: &[u8],
) -> Option<Local<'s, v8::Value>> {
    if !prop_bool(scope, global, "isSecureContext") {
        return None;
    }
    let alg_s = v8::String::new(scope, algorithm_json)?;
    let alg = v8::json::parse(scope, alg_s)?;
    let mat_u8 = crate::webidl::fetch::fetch_helpers::vec_to_u8_array(scope, material);
    let key = make_key(
        scope,
        global,
        key_type,
        extractable,
        alg,
        usages,
        mat_u8.into(),
    )?;
    Some(key.into())
}

/// Build the `TypedArray` / `DataView` node referencing `buf_node`.
pub(super) fn make_view_wire_node(
    is_dv: bool,
    kind: TypedArrayKind,
    buf_node: usize,
    byte_offset: usize,
    byte_len: usize,
) -> WireNode {
    if is_dv {
        WireNode::DataView {
            buf_node,
            byte_offset,
            byte_len,
        }
    } else {
        let bpe = kind.bytes_per_element();
        WireNode::TypedArray {
            kind,
            buf_node,
            byte_offset,
            elem_len: byte_len / bpe,
        }
    }
}

/// Helper to silence unused-import warnings when `WireVal` is referenced.
pub(super) fn _wire_val_marker(_: &WireVal) {}

// ============================================================================
// Cross-Isolate `ReadableStream` transfer (WHATWG Streams §4.2.5)
// ============================================================================

fn send_stream_pkt(
    scope: &mut v8::PinScope<'_, '_>,
    port: Local<'_, v8::Object>,
    tag: &str,
    field: Option<(&str, Local<'_, v8::Value>)>,
) -> bool {
    let pkt = v8::Object::new(scope);
    set_prop_str(scope, pkt, "t", tag);
    if let Some((k, v)) = field {
        set_prop(scope, pkt, k, v);
    }
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, port, "postMessage", &[pkt.into()]);
    if tc.has_caught() {
        tc.reset();
        return false;
    }
    true
}

webidl_cb!(fn cb_xrs_sender_read_ok(scope, args) -> Option<()> {
    let port = as_obj(args.data())?;
    let res = as_obj(args.get(0));
    if res.is_some_and(|ro| prop_bool(scope, ro, "done")) {
        send_stream_pkt(scope, port, "close", None);
        let _ = call_method(scope, port, "close", &[]);
        return None;
    }
    let val = res
        .and_then(|ro| get_prop(scope, ro, "value"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    if !send_stream_pkt(scope, port, "chunk", Some(("v", val))) {
        let fallback = v8_str(scope, "DataCloneError");
        send_stream_pkt(scope, port, "error", Some(("v", fallback.into())));
        let _ = call_method(scope, port, "close", &[]);
    }
});

webidl_cb!(fn cb_xrs_sender_read_err(scope, args) -> Option<()> {
    let port = as_obj(args.data())?;
    let err = args.get(0);
    if !send_stream_pkt(scope, port, "error", Some(("v", err))) {
        let fallback = v8_str(scope, "Stream error");
        send_stream_pkt(scope, port, "error", Some(("v", fallback.into())));
    }
    let _ = call_method(scope, port, "close", &[]);
});

webidl_cb!(fn cb_xrs_sender_onmsg(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let reader = idx_obj(scope, ctx, 0)?;
    let port = idx_obj(scope, ctx, 1)?;
    let ev = as_obj(args.get(0))?;
    let msg = prop_obj(scope, ev, "data")?;
    let tag = prop_str_lossy(scope, msg, "t").unwrap_or_default();
    match tag.as_str() {
        "pull" => {
            if let Some(prom) = call_method(scope, reader, "read", &[]).and_then(as_obj) {
                let on_ok = mk_fn(scope, cb_xrs_sender_read_ok, "", 1, port.into());
                let on_err = mk_fn(scope, cb_xrs_sender_read_err, "", 1, port.into());
                let _ = call_method(scope, prom, "then", &[on_ok.into(), on_err.into()]);
            }
        }
        "cancel" => {
            let reason = get_prop(scope, msg, "r").unwrap_or_else(|| v8::undefined(scope).into());
            let _ = call_method(scope, reader, "cancel", &[reason]);
            let _ = call_method(scope, port, "close", &[]);
        }
        _ => {}
    }
});

/// Bridge transferred `ReadableStream`s on the sender Isolate into entangled
/// [`CrossThreadPortEndpoint`]s for the destination Isolate (WHATWG Streams §4.2.5).
pub(super) fn bridge_readable_streams_for_cross_thread_transfer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    streams: &[Local<'s, v8::Object>],
) -> Option<Vec<Arc<CrossThreadPortEndpoint>>> {
    if streams.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity(streams.len());
    for &rs in streams {
        if prop_bool(scope, rs, "locked") {
            throw_dom_exception(
                scope,
                "Failed to execute 'postMessage': ReadableStream in transfer list was locked during serialization.",
                "DataCloneError",
            );
            return None;
        }
        let reader = call_method(scope, rs, "getReader", &[]).and_then(as_obj)?;
        let (sender_ep, receiver_ep) = CrossThreadPortEndpoint::new_entangled_pair();
        let sender_port = message_port::materialize_cross_thread_port(scope, global, sender_ep)?;
        let ctx = v8::Array::new(scope, 2);
        ctx.set_index(scope, 0, reader.into());
        ctx.set_index(scope, 1, sender_port.into());
        let onmsg = mk_fn(scope, cb_xrs_sender_onmsg, "", 1, ctx.into());
        set_prop(scope, sender_port, "onmessage", onmsg.into());
        out.push(receiver_ep);
    }
    Some(out)
}

webidl_cb!(fn cb_xrs_recv_onmsg(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let ctrl = idx_obj(scope, ctx, 0)?;
    let port = idx_obj(scope, ctx, 1)?;
    let ev = as_obj(args.get(0))?;
    let msg = prop_obj(scope, ev, "data")?;
    let tag = prop_str_lossy(scope, msg, "t").unwrap_or_default();
    match tag.as_str() {
        "chunk" => {
            let val = get_prop(scope, msg, "v").unwrap_or_else(|| v8::undefined(scope).into());
            let _ = call_method(scope, ctrl, "enqueue", &[val]);
        }
        "close" => {
            let _ = call_method(scope, ctrl, "close", &[]);
            let _ = call_method(scope, port, "close", &[]);
        }
        "error" => {
            let err = get_prop(scope, msg, "v").unwrap_or_else(|| v8::undefined(scope).into());
            let _ = call_method(scope, ctrl, "error", &[err]);
            let _ = call_method(scope, port, "close", &[]);
        }
        _ => {}
    }
});

webidl_cb!(fn cb_xrs_recv_start(scope, args) -> Option<()> {
    let port = as_obj(args.data())?;
    let ctrl = args.get(0);
    let ctx = v8::Array::new(scope, 2);
    ctx.set_index(scope, 0, ctrl);
    ctx.set_index(scope, 1, port.into());
    let onmsg = mk_fn(scope, cb_xrs_recv_onmsg, "", 1, ctx.into());
    set_prop(scope, port, "onmessage", onmsg.into());
});

webidl_cb!(fn cb_xrs_recv_pull(scope, args) -> Option<()> {
    let port = as_obj(args.data())?;
    send_stream_pkt(scope, port, "pull", None);
});

webidl_cb!(fn cb_xrs_recv_cancel(scope, args) -> Option<()> {
    let port = as_obj(args.data())?;
    let reason = if args.length() > 0 {
        args.get(0)
    } else {
        v8::undefined(scope).into()
    };
    if !send_stream_pkt(scope, port, "cancel", Some(("r", reason))) {
        send_stream_pkt(scope, port, "cancel", None);
    }
    let _ = call_method(scope, port, "close", &[]);
});

/// Materialize a cross-Isolate transferred `ReadableStream` backed by `rx_port`.
pub(super) fn materialize_transferred_readable_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rx_port: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let rs_ctor = sc_intrinsic_fn(scope, global, "ReadableStream")?;
    let source = v8::Object::new(scope);
    let start_f = mk_fn(scope, cb_xrs_recv_start, "start", 1, rx_port.into());
    let pull_f = mk_fn(scope, cb_xrs_recv_pull, "pull", 1, rx_port.into());
    let cancel_f = mk_fn(scope, cb_xrs_recv_cancel, "cancel", 1, rx_port.into());
    set_prop(scope, source, "start", start_f.into());
    set_prop(scope, source, "pull", pull_f.into());
    set_prop(scope, source, "cancel", cancel_f.into());
    rs_ctor.new_instance(scope, &[source.into()])
}
