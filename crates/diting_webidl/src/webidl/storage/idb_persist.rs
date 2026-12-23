//! JSON-safe `[root, heap]` tuple adapter for IndexedDB persistence across V8
//! realms and on-disk `OriginStorage` snapshots.
//!
//! All structured-clone graph walking lives in [`crate::worker_wire`]; this
//! module is a pure flat codec between [`WirePayload`] and the JSON-safe V8
//! `[root, heap]` wire format stored on disk.

use std::sync::Arc;
use v8::Local;

use crate::webidl::core::v8_util::{as_arr, idx_arr, idx_bool, idx_f64, idx_str_lossy, idx_u32};
use crate::webidl::fetch::blob_form::{call_global, v8_str};
use crate::webidl::fetch::fetch_helpers::{decode_base64_clean, encode_base64};
use crate::worker_wire::{
    deserialize_storage_payload, make_wtf16, read_wtf16, serialize_for_storage, TypedArrayKind,
    WireNode, WirePayload, WireVal,
};

fn arr_def(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, &idx.to_string());
    let _ = arr.create_data_property(scope, k.into(), val);
}

fn tuple2<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag: &str,
    a: Local<'_, v8::Value>,
) -> Local<'s, v8::Array> {
    let arr = v8::Array::new(scope, 2);
    let tv = v8_str(scope, tag);
    arr_def(scope, arr, 0, tv.into());
    arr_def(scope, arr, 1, a);
    arr
}

fn encode_f64<'s>(scope: &mut v8::PinScope<'s, '_>, n: f64) -> Local<'s, v8::Array> {
    if n.is_nan() {
        let s = v8_str(scope, "NaN");
        tuple2(scope, "nf", s.into())
    } else if n == f64::INFINITY {
        let s = v8_str(scope, "Inf");
        tuple2(scope, "nf", s.into())
    } else if n == f64::NEG_INFINITY {
        let s = v8_str(scope, "-Inf");
        tuple2(scope, "nf", s.into())
    } else if n == 0.0 && n.is_sign_negative() {
        let s = v8_str(scope, "-0");
        tuple2(scope, "nf", s.into())
    } else {
        let nv = v8::Number::new(scope, n);
        tuple2(scope, "n", nv.into())
    }
}

fn decode_f64(scope: &mut v8::PinScope<'_, '_>, node: Local<'_, v8::Value>) -> f64 {
    let Some(arr) = as_arr(node) else {
        return 0.0;
    };
    let tag = idx_str_lossy(scope, arr, 0).unwrap_or_default();
    match tag.as_str() {
        "n" => idx_f64(scope, arr, 1).unwrap_or(0.0),
        "nf" => match idx_str_lossy(scope, arr, 1).unwrap_or_default().as_str() {
            "NaN" => f64::NAN,
            "Inf" => f64::INFINITY,
            "-Inf" => f64::NEG_INFINITY,
            "-0" => -0.0,
            _ => 0.0,
        },
        _ => 0.0,
    }
}

fn bigint_to_v8_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sign_bit: bool,
    words: &[u64],
) -> Local<'s, v8::String> {
    let bi = if words.is_empty() {
        v8::BigInt::new_from_u64(scope, 0)
    } else {
        v8::BigInt::new_from_words(scope, sign_bit, words)
            .unwrap_or_else(|| v8::BigInt::new_from_u64(scope, 0))
    };
    bi.to_string(scope).unwrap_or_else(|| v8_str(scope, "0"))
}

fn v8_str_to_bigint(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    s: Local<'_, v8::Value>,
) -> (bool, Vec<u64>) {
    let bi = call_global(scope, global, "BigInt", &[s])
        .and_then(|v| Local::<v8::BigInt>::try_from(v).ok())
        .unwrap_or_else(|| v8::BigInt::new_from_u64(scope, 0));
    let wc = bi.word_count();
    let mut words = vec![0u64; wc];
    let (sign_bit, _) = bi.to_words_array(&mut words);
    (sign_bit, words)
}

fn wire_val_to_tuple<'s>(scope: &mut v8::PinScope<'s, '_>, v: &WireVal) -> Local<'s, v8::Value> {
    match v {
        WireVal::Undefined => {
            let a = v8::Array::new(scope, 1);
            let tv = v8_str(scope, "u");
            arr_def(scope, a, 0, tv.into());
            a.into()
        }
        WireVal::Null => {
            let a = v8::Array::new(scope, 1);
            let tv = v8_str(scope, "l");
            arr_def(scope, a, 0, tv.into());
            a.into()
        }
        WireVal::Bool(b) => {
            let bv = v8::Boolean::new(scope, *b);
            tuple2(scope, "b", bv.into()).into()
        }
        WireVal::Number(n) => encode_f64(scope, *n).into(),
        WireVal::BigInt { sign_bit, words } => {
            let s = bigint_to_v8_str(scope, *sign_bit, words);
            tuple2(scope, "i", s.into()).into()
        }
        WireVal::Str(units) => {
            let s = make_wtf16(scope, units);
            tuple2(scope, "s", s.into()).into()
        }
        WireVal::Node(id) => {
            let id_v = v8::Integer::new_from_unsigned(scope, *id as u32);
            tuple2(scope, "r", id_v.into()).into()
        }
    }
}

fn wire_node_to_tuple<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: &WireNode,
) -> Local<'s, v8::Value> {
    match node {
        WireNode::ArrayBuffer(bytes) => {
            let bs = v8_str(scope, &encode_base64(bytes));
            tuple2(scope, "ab", bs.into()).into()
        }
        WireNode::DataView {
            buf_node,
            byte_offset,
            byte_len,
        } => {
            let n = v8::Array::new(scope, 4);
            let tv = v8_str(scope, "dv");
            let buf_r = wire_val_to_tuple(scope, &WireVal::Node(*buf_node));
            let ov = v8::Number::new(scope, *byte_offset as f64);
            let lv = v8::Number::new(scope, *byte_len as f64);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, buf_r);
            arr_def(scope, n, 2, ov.into());
            arr_def(scope, n, 3, lv.into());
            n.into()
        }
        WireNode::TypedArray {
            kind,
            buf_node,
            byte_offset,
            elem_len,
        } => {
            let n = v8::Array::new(scope, 5);
            let tv = v8_str(scope, "ta");
            let cn = v8_str(scope, kind.ctor_name());
            let buf_r = wire_val_to_tuple(scope, &WireVal::Node(*buf_node));
            let ov = v8::Number::new(scope, *byte_offset as f64);
            let elv = v8::Number::new(scope, *elem_len as f64);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, cn.into());
            arr_def(scope, n, 2, buf_r);
            arr_def(scope, n, 3, ov.into());
            arr_def(scope, n, 4, elv.into());
            n.into()
        }
        WireNode::File {
            bytes,
            mime,
            name,
            last_modified,
        } => {
            let n = v8::Array::new(scope, 5);
            let tv = v8_str(scope, "fi");
            let bs = v8_str(scope, &encode_base64(bytes));
            let nm = make_wtf16(scope, name);
            let tp = v8_str(scope, mime);
            let lmv = v8::Number::new(scope, *last_modified);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, bs.into());
            arr_def(scope, n, 2, nm.into());
            arr_def(scope, n, 3, tp.into());
            arr_def(scope, n, 4, lmv.into());
            n.into()
        }
        WireNode::Blob { bytes, mime } => {
            let n = v8::Array::new(scope, 3);
            let tv = v8_str(scope, "bl");
            let bs = v8_str(scope, &encode_base64(bytes));
            let tp = v8_str(scope, mime);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, bs.into());
            arr_def(scope, n, 2, tp.into());
            n.into()
        }
        WireNode::FileList { items } => {
            let arr = v8::Array::new(scope, items.len() as i32);
            for (i, item) in items.iter().enumerate() {
                let sv = wire_val_to_tuple(scope, item);
                arr_def(scope, arr, i as u32, sv);
            }
            tuple2(scope, "fl", arr.into()).into()
        }
        WireNode::ImageData {
            width,
            height,
            data,
        } => {
            let n = v8::Array::new(scope, 4);
            let tv = v8_str(scope, "id");
            let wv = v8::Integer::new_from_unsigned(scope, *width);
            let hv = v8::Integer::new_from_unsigned(scope, *height);
            let bs = v8_str(scope, &encode_base64(data));
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, wv.into());
            arr_def(scope, n, 2, hv.into());
            arr_def(scope, n, 3, bs.into());
            n.into()
        }
        WireNode::ImageBitmap { width, height, .. } => {
            let n = v8::Array::new(scope, 3);
            let tv = v8_str(scope, "ib");
            let wv = v8::Number::new(scope, *width);
            let hv = v8::Number::new(scope, *height);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, wv.into());
            arr_def(scope, n, 2, hv.into());
            n.into()
        }
        WireNode::DomRect {
            readonly,
            x,
            y,
            width,
            height,
        } => {
            let n = v8::Array::new(scope, 6);
            let tv = v8_str(scope, "dr");
            let rv = v8::Boolean::new(scope, *readonly);
            let xv = encode_f64(scope, *x);
            let yv = encode_f64(scope, *y);
            let wv = encode_f64(scope, *width);
            let hv = encode_f64(scope, *height);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, rv.into());
            arr_def(scope, n, 2, xv.into());
            arr_def(scope, n, 3, yv.into());
            arr_def(scope, n, 4, wv.into());
            arr_def(scope, n, 5, hv.into());
            n.into()
        }
        WireNode::DomPoint {
            readonly,
            x,
            y,
            z,
            w,
        } => {
            let n = v8::Array::new(scope, 6);
            let tv = v8_str(scope, "dp");
            let rv = v8::Boolean::new(scope, *readonly);
            let xv = encode_f64(scope, *x);
            let yv = encode_f64(scope, *y);
            let zv = encode_f64(scope, *z);
            let wv = encode_f64(scope, *w);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, rv.into());
            arr_def(scope, n, 2, xv.into());
            arr_def(scope, n, 3, yv.into());
            arr_def(scope, n, 4, zv.into());
            arr_def(scope, n, 5, wv.into());
            n.into()
        }
        WireNode::Date(ms) => {
            let ms_n = encode_f64(scope, *ms);
            tuple2(scope, "dt", ms_n.into()).into()
        }
        WireNode::RegExp { source, flags } => {
            let n = v8::Array::new(scope, 3);
            let tv = v8_str(scope, "rx");
            let src = make_wtf16(scope, source);
            let fl = v8_str(scope, flags);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, src.into());
            arr_def(scope, n, 2, fl.into());
            n.into()
        }
        WireNode::BoxedBool(b) => {
            let bv = v8::Boolean::new(scope, *b);
            tuple2(scope, "bo", bv.into()).into()
        }
        WireNode::BoxedNumber(num) => {
            let nn = encode_f64(scope, *num);
            tuple2(scope, "no", nn.into()).into()
        }
        WireNode::BoxedString(units) => {
            let sv = make_wtf16(scope, units);
            tuple2(scope, "so", sv.into()).into()
        }
        WireNode::BoxedBigInt { sign_bit, words } => {
            let bs = bigint_to_v8_str(scope, *sign_bit, words);
            tuple2(scope, "bio", bs.into()).into()
        }
        WireNode::DomException { name, message } => {
            let n = v8::Array::new(scope, 3);
            let tv = v8_str(scope, "dx");
            let msg = make_wtf16(scope, message);
            let nm = v8_str(scope, name);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, msg.into());
            arr_def(scope, n, 2, nm.into());
            n.into()
        }
        WireNode::Error {
            ctor,
            has_message,
            message,
            stack,
            cause,
        } => {
            let len = if cause.is_some() { 6 } else { 5 };
            let n = v8::Array::new(scope, len);
            let tv = v8_str(scope, "er");
            let cn = v8_str(scope, ctor);
            let hm = v8::Boolean::new(scope, *has_message);
            let msg = make_wtf16(scope, message);
            let st_v: Local<v8::Value> = match stack {
                Some(u) => make_wtf16(scope, u).into(),
                None => v8::null(scope).into(),
            };
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, cn.into());
            arr_def(scope, n, 2, hm.into());
            arr_def(scope, n, 3, msg.into());
            arr_def(scope, n, 4, st_v);
            if let Some(c_val) = cause {
                let cv = wire_val_to_tuple(scope, c_val);
                arr_def(scope, n, 5, cv);
            }
            n.into()
        }
        WireNode::OpfsHandle { origin, path, kind } => {
            let n = v8::Array::new(scope, 4);
            let tv = v8_str(scope, "op");
            let ov = v8_str(scope, origin);
            let pv = v8_str(scope, path);
            let kv = v8_str(scope, kind);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, ov.into());
            arr_def(scope, n, 2, pv.into());
            arr_def(scope, n, 3, kv.into());
            n.into()
        }
        WireNode::Map { entries } => {
            let pairs = v8::Array::new(scope, entries.len() as i32);
            for (i, (k, v)) in entries.iter().enumerate() {
                let p = v8::Array::new(scope, 2);
                let sk = wire_val_to_tuple(scope, k);
                let sv = wire_val_to_tuple(scope, v);
                arr_def(scope, p, 0, sk);
                arr_def(scope, p, 1, sv);
                arr_def(scope, pairs, i as u32, p.into());
            }
            tuple2(scope, "mp", pairs.into()).into()
        }
        WireNode::Set { items } => {
            let arr = v8::Array::new(scope, items.len() as i32);
            for (i, v) in items.iter().enumerate() {
                let sv = wire_val_to_tuple(scope, v);
                arr_def(scope, arr, i as u32, sv);
            }
            tuple2(scope, "st", arr.into()).into()
        }
        WireNode::Array { len, entries } => {
            let props = v8::Array::new(scope, entries.len() as i32);
            for (i, (k, v)) in entries.iter().enumerate() {
                let p = v8::Array::new(scope, 2);
                let ks: Local<v8::Value> = match k {
                    WireVal::Number(idx_f) => v8_str(scope, &(*idx_f as u32).to_string()).into(),
                    WireVal::Str(units) => make_wtf16(scope, units).into(),
                    _ => v8_str(scope, "").into(),
                };
                let sv = wire_val_to_tuple(scope, v);
                arr_def(scope, p, 0, ks);
                arr_def(scope, p, 1, sv);
                arr_def(scope, props, i as u32, p.into());
            }
            let n = v8::Array::new(scope, 3);
            let tv = v8_str(scope, "ar");
            let lv = v8::Number::new(scope, *len as f64);
            arr_def(scope, n, 0, tv.into());
            arr_def(scope, n, 1, lv.into());
            arr_def(scope, n, 2, props.into());
            n.into()
        }
        WireNode::Object { props } => {
            let arr = v8::Array::new(scope, props.len() as i32);
            for (i, (k, v)) in props.iter().enumerate() {
                let p = v8::Array::new(scope, 2);
                let ks = make_wtf16(scope, k);
                let sv = wire_val_to_tuple(scope, v);
                arr_def(scope, p, 0, ks.into());
                arr_def(scope, p, 1, sv);
                arr_def(scope, arr, i as u32, p.into());
            }
            tuple2(scope, "ob", arr.into()).into()
        }
        _ => {
            let a = v8::Array::new(scope, 1);
            let tv = v8_str(scope, "u");
            arr_def(scope, a, 0, tv.into());
            a.into()
        }
    }
}

fn tuple_to_wire_val(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Value>,
) -> WireVal {
    let Some(arr) = as_arr(node) else {
        return WireVal::Undefined;
    };
    let tag = idx_str_lossy(scope, arr, 0).unwrap_or_default();
    match tag.as_str() {
        "u" => WireVal::Undefined,
        "l" => WireVal::Null,
        "b" => WireVal::Bool(idx_bool(scope, arr, 1)),
        "n" | "nf" => WireVal::Number(decode_f64(scope, node)),
        "i" => {
            let s = arr
                .get_index(scope, 1)
                .unwrap_or_else(|| v8_str(scope, "0").into());
            let (sign_bit, words) = v8_str_to_bigint(scope, global, s);
            WireVal::BigInt { sign_bit, words }
        }
        "s" => {
            let units = arr
                .get_index(scope, 1)
                .and_then(|v| v.to_string(scope))
                .map(|s| read_wtf16(scope, s))
                .unwrap_or_else(|| Arc::from([]));
            WireVal::Str(units)
        }
        "r" => WireVal::Node(idx_u32(scope, arr, 1).unwrap_or(0) as usize),
        _ => WireVal::Undefined,
    }
}

fn read_wtf16_idx(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
) -> Arc<[u16]> {
    arr.get_index(scope, idx)
        .and_then(|v| v.to_string(scope))
        .map(|s| read_wtf16(scope, s))
        .unwrap_or_else(|| Arc::from([]))
}

fn tuple_to_wire_node(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Array>,
) -> WireNode {
    let tag = idx_str_lossy(scope, node, 0).unwrap_or_default();
    match tag.as_str() {
        "ab" => {
            let b64 = idx_str_lossy(scope, node, 1).unwrap_or_default();
            WireNode::ArrayBuffer(decode_base64_clean(&b64).into())
        }
        "dv" => {
            let buf_node = node
                .get_index(scope, 1)
                .and_then(as_arr)
                .and_then(|r| idx_u32(scope, r, 1))
                .unwrap_or(0) as usize;
            let byte_offset = idx_f64(scope, node, 2).unwrap_or(0.0).max(0.0) as usize;
            let byte_len = idx_f64(scope, node, 3).unwrap_or(0.0).max(0.0) as usize;
            WireNode::DataView {
                buf_node,
                byte_offset,
                byte_len,
            }
        }
        "ta" => {
            let cn = idx_str_lossy(scope, node, 1).unwrap_or_else(|| "Uint8Array".to_string());
            let buf_node = node
                .get_index(scope, 2)
                .and_then(as_arr)
                .and_then(|r| idx_u32(scope, r, 1))
                .unwrap_or(0) as usize;
            let byte_offset = idx_f64(scope, node, 3).unwrap_or(0.0).max(0.0) as usize;
            let elem_len = idx_f64(scope, node, 4).unwrap_or(0.0).max(0.0) as usize;
            WireNode::TypedArray {
                kind: TypedArrayKind::from_ctor_name(&cn),
                buf_node,
                byte_offset,
                elem_len,
            }
        }
        "fi" => {
            let b64 = idx_str_lossy(scope, node, 1).unwrap_or_default();
            let name = read_wtf16_idx(scope, node, 2);
            let mime = idx_str_lossy(scope, node, 3).unwrap_or_default();
            let last_modified = idx_f64(scope, node, 4).unwrap_or(0.0);
            WireNode::File {
                bytes: decode_base64_clean(&b64).into(),
                mime,
                name,
                last_modified,
            }
        }
        "bl" => {
            let b64 = idx_str_lossy(scope, node, 1).unwrap_or_default();
            let mime = idx_str_lossy(scope, node, 2).unwrap_or_default();
            WireNode::Blob {
                bytes: decode_base64_clean(&b64).into(),
                mime,
            }
        }
        "fl" => {
            let mut items = Vec::new();
            if let Some(arr) = idx_arr(scope, node, 1) {
                for i in 0..arr.length() {
                    if let Some(v) = arr.get_index(scope, i) {
                        items.push(tuple_to_wire_val(scope, global, v));
                    }
                }
            }
            WireNode::FileList { items }
        }
        "id" => {
            let width = idx_u32(scope, node, 1).unwrap_or(1);
            let height = idx_u32(scope, node, 2).unwrap_or(1);
            let b64 = idx_str_lossy(scope, node, 3).unwrap_or_default();
            WireNode::ImageData {
                width,
                height,
                data: decode_base64_clean(&b64).into(),
            }
        }
        "ib" => WireNode::ImageBitmap {
            width: idx_f64(scope, node, 1).unwrap_or(0.0),
            height: idx_f64(scope, node, 2).unwrap_or(0.0),
            rgba: None,
        },
        "dr" => WireNode::DomRect {
            readonly: idx_bool(scope, node, 1),
            x: node
                .get_index(scope, 2)
                .map_or(0.0, |v| decode_f64(scope, v)),
            y: node
                .get_index(scope, 3)
                .map_or(0.0, |v| decode_f64(scope, v)),
            width: node
                .get_index(scope, 4)
                .map_or(0.0, |v| decode_f64(scope, v)),
            height: node
                .get_index(scope, 5)
                .map_or(0.0, |v| decode_f64(scope, v)),
        },
        "dp" => WireNode::DomPoint {
            readonly: idx_bool(scope, node, 1),
            x: node
                .get_index(scope, 2)
                .map_or(0.0, |v| decode_f64(scope, v)),
            y: node
                .get_index(scope, 3)
                .map_or(0.0, |v| decode_f64(scope, v)),
            z: node
                .get_index(scope, 4)
                .map_or(0.0, |v| decode_f64(scope, v)),
            w: node
                .get_index(scope, 5)
                .map_or(1.0, |v| decode_f64(scope, v)),
        },
        "dt" => {
            let ms = node
                .get_index(scope, 1)
                .map_or(0.0, |v| decode_f64(scope, v));
            WireNode::Date(ms)
        }
        "rx" => WireNode::RegExp {
            source: read_wtf16_idx(scope, node, 1),
            flags: idx_str_lossy(scope, node, 2).unwrap_or_default(),
        },
        "bo" => WireNode::BoxedBool(idx_bool(scope, node, 1)),
        "no" => WireNode::BoxedNumber(
            node.get_index(scope, 1)
                .map_or(0.0, |v| decode_f64(scope, v)),
        ),
        "so" => WireNode::BoxedString(read_wtf16_idx(scope, node, 1)),
        "bio" => {
            let s = node
                .get_index(scope, 1)
                .unwrap_or_else(|| v8_str(scope, "0").into());
            let (sign_bit, words) = v8_str_to_bigint(scope, global, s);
            WireNode::BoxedBigInt { sign_bit, words }
        }
        "dx" => WireNode::DomException {
            message: read_wtf16_idx(scope, node, 1),
            name: idx_str_lossy(scope, node, 2).unwrap_or_else(|| "Error".to_string()),
        },
        "er" => {
            let ctor = idx_str_lossy(scope, node, 1).unwrap_or_else(|| "Error".to_string());
            let has_message = idx_bool(scope, node, 2);
            let message = read_wtf16_idx(scope, node, 3);
            let stack = node
                .get_index(scope, 4)
                .filter(|v| v.is_string())
                .and_then(|v| v.to_string(scope))
                .map(|s| read_wtf16(scope, s));
            let cause = (node.length() > 5)
                .then(|| node.get_index(scope, 5))
                .flatten()
                .map(|v| tuple_to_wire_val(scope, global, v));
            WireNode::Error {
                ctor,
                has_message,
                message,
                stack,
                cause,
            }
        }
        "op" => WireNode::OpfsHandle {
            origin: idx_str_lossy(scope, node, 1).unwrap_or_default(),
            path: idx_str_lossy(scope, node, 2).unwrap_or_default(),
            kind: idx_str_lossy(scope, node, 3).unwrap_or_default(),
        },
        "mp" => {
            let mut entries = Vec::new();
            if let Some(pairs) = idx_arr(scope, node, 1) {
                for i in 0..pairs.length() {
                    if let Some(p) = idx_arr(scope, pairs, i) {
                        if let (Some(kn), Some(vn)) = (p.get_index(scope, 0), p.get_index(scope, 1))
                        {
                            entries.push((
                                tuple_to_wire_val(scope, global, kn),
                                tuple_to_wire_val(scope, global, vn),
                            ));
                        }
                    }
                }
            }
            WireNode::Map { entries }
        }
        "st" => {
            let mut items = Vec::new();
            if let Some(arr) = idx_arr(scope, node, 1) {
                for i in 0..arr.length() {
                    if let Some(vn) = arr.get_index(scope, i) {
                        items.push(tuple_to_wire_val(scope, global, vn));
                    }
                }
            }
            WireNode::Set { items }
        }
        "ar" => {
            let len = idx_u32(scope, node, 1).unwrap_or(0);
            let mut entries = Vec::new();
            if let Some(props) = idx_arr(scope, node, 2) {
                for i in 0..props.length() {
                    if let Some(p) = idx_arr(scope, props, i) {
                        if let (Some(k), Some(vn)) = (p.get_index(scope, 0), p.get_index(scope, 1))
                        {
                            let ks = k.to_string(scope).unwrap_or_else(|| v8_str(scope, ""));
                            let k_str = ks.to_rust_string_lossy(scope);
                            let ek = if let Ok(idx_n) = k_str.parse::<u32>() {
                                WireVal::Number(idx_n as f64)
                            } else {
                                WireVal::Str(read_wtf16(scope, ks))
                            };
                            entries.push((ek, tuple_to_wire_val(scope, global, vn)));
                        }
                    }
                }
            }
            WireNode::Array { len, entries }
        }
        "ob" => {
            let mut props = Vec::new();
            if let Some(arr) = idx_arr(scope, node, 1) {
                for i in 0..arr.length() {
                    if let Some(p) = idx_arr(scope, arr, i) {
                        if let (Some(k), Some(vn)) = (p.get_index(scope, 0), p.get_index(scope, 1))
                        {
                            if let Some(ks) = k.to_string(scope) {
                                props.push((
                                    read_wtf16(scope, ks),
                                    tuple_to_wire_val(scope, global, vn),
                                ));
                            }
                        }
                    }
                }
            }
            WireNode::Object { props }
        }
        _ => WireNode::Object { props: Vec::new() },
    }
}

/// Serialize a live JS value into a JSON-safe V8 `[root, heap]` tuple via the
/// unified [`crate::worker_wire`] codec.
pub(crate) fn idb_serialize_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let payload = serialize_for_storage(scope, global, value);
    let root = wire_val_to_tuple(scope, &payload.root);
    let heap = v8::Array::new(scope, payload.nodes.len() as i32);
    for (idx, node) in payload.nodes.iter().enumerate() {
        let tn = wire_node_to_tuple(scope, node);
        arr_def(scope, heap, idx as u32, tn);
    }
    let out = v8::Array::new(scope, 2);
    arr_def(scope, out, 0, root);
    arr_def(scope, out, 1, heap.into());
    out.into()
}

/// Deserialize a `[root, heap]` tuple produced by [`idb_serialize_value`] back
/// into live JS values via the unified [`crate::worker_wire`] codec.
pub(crate) fn idb_deserialize_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    encoded: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(pair) = as_arr(encoded) else {
        return encoded;
    };
    let Some(root_v) = pair.get_index(scope, 0) else {
        return v8::undefined(scope).into();
    };
    // Legacy/fallback bare primitive not wrapped in a tagged `[tag, ...]` tuple.
    if as_arr(root_v).is_none() {
        return encoded;
    }
    let root = tuple_to_wire_val(scope, global, root_v);
    let mut nodes = Vec::new();
    if let Some(heap) = idx_arr(scope, pair, 1) {
        const MAX_IDB_HEAP_NODES: usize = 100_000;
        let n = (heap.length() as usize).min(MAX_IDB_HEAP_NODES);
        nodes.reserve(n);
        for idx in 0..n {
            let wn = idx_arr(scope, heap, idx as u32)
                .map(|arr| tuple_to_wire_node(scope, global, arr))
                .unwrap_or(WireNode::Object { props: Vec::new() });
            nodes.push(wn);
        }
    }
    deserialize_storage_payload(
        scope,
        global,
        WirePayload {
            nodes,
            root,
            ports: Vec::new(),
            stream_ports: Vec::new(),
        },
    )
}
