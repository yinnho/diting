//! Cross-Isolate encoding & decoding helpers for `SharedArrayBuffer`,
//! `WebAssembly.Module`, `CryptoKey`, and `ImageBitmap` RGBA pixels.
//! Split out of `encode.rs` / `decode.rs` to stay well under the god-file cap.

use std::sync::Arc;
use v8::Local;

use super::{get_ctor, throw_range_err, TypedArrayKind, WireNode, WireVal};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_util::{
    as_obj, idx_bool, priv_get, priv_set, prop_bool, prop_str_lossy,
};
use crate::webidl::crypto::crypto_keys::{key_material, key_usages_vec, make_key};
use crate::webidl::fetch::blob_form::{call_method, get_prop, v8_str};
use crate::webidl::streams::message_port;
use crate::webidl::streams::streams_core::{rs_rec_priv, ts_pair_of, ws_stream_rec};
use crate::webidl::worker::clone_helpers::{PRIV_IB_DETACHED, PRIV_OC_DETACHED};

#[derive(Default)]
pub(super) struct ParsedTransfers<'s> {
    pub abs: Vec<Local<'s, v8::ArrayBuffer>>,
    pub ports: Vec<Local<'s, v8::Object>>,
    pub image_bitmaps: Vec<Local<'s, v8::Object>>,
    pub offscreen_canvases: Vec<Local<'s, v8::Object>>,
    pub readable_streams: Vec<Local<'s, v8::Object>>,
    pub writable_streams: Vec<Local<'s, v8::Object>>,
    pub transform_streams: Vec<Local<'s, v8::Object>>,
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
        if allow_in_realm_streams {
            if let Some(so) = as_obj(item) {
                if let Some(rs_rec) = rs_rec_priv(scope, so) {
                    if idx_bool(scope, rs_rec, 4) {
                        throw_dom_exception(
                            scope,
                            &format!(
                                "Failed to execute '{api}': ReadableStream in transfer list is locked."
                            ),
                            "DataCloneError",
                        );
                        return None;
                    }
                    tx.readable_streams.push(so);
                    continue;
                }
                if let Some(ws_rec) = ws_stream_rec(scope, so) {
                    if idx_bool(scope, ws_rec, 1) {
                        throw_dom_exception(
                            scope,
                            &format!(
                                "Failed to execute '{api}': WritableStream in transfer list is locked."
                            ),
                            "DataCloneError",
                        );
                        return None;
                    }
                    tx.writable_streams.push(so);
                    continue;
                }
                if let Some((orig_r, orig_w)) = ts_pair_of(scope, so) {
                    let r_locked = rs_rec_priv(scope, orig_r)
                        .is_some_and(|r| idx_bool(scope, r, 4))
                        || prop_bool(scope, orig_r, "locked");
                    let w_locked = ws_stream_rec(scope, orig_w)
                        .is_some_and(|w| idx_bool(scope, w, 1))
                        || prop_bool(scope, orig_w, "locked");
                    if r_locked || w_locked {
                        throw_dom_exception(
                            scope,
                            &format!(
                                "Failed to execute '{api}': TransformStream in transfer list is locked."
                            ),
                            "DataCloneError",
                        );
                        return None;
                    }
                    tx.transform_streams.push(so);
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
