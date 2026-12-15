//! Phase D1p+: Cycle-safe structured persistence for IndexedDB keys & values
//! across V8 realms and on-disk `OriginStorage` JSON snapshots.
//!
//! Encodes any IndexedDB-clonable JS value into a pure JSON-serializable V8 tuple
//! `[root_node, heap_array]` and reconstructs live V8 values (including primitives,
//! `-0`/`NaN`/`±Infinity`, `BigInt`, `Date`, `RegExp`, boxed primitives, `Error` /
//! `DOMException`, `ArrayBuffer`, `DataView`, TypedArrays sharing buffers, `Blob`,
//! `File`, `Map`, `Set`, sparse/expando `Array`s, and cyclic/shared objects).

use v8::Local;

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::fetch_helpers_d1j::{decode_base64_clean, encode_base64};

fn make_ab_from_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: &[u8],
) -> Local<'s, v8::ArrayBuffer> {
    let ab = v8::ArrayBuffer::new(scope, bytes.len());
    if !bytes.is_empty() {
        let bs = ab.get_backing_store();
        for (i, &b) in bytes.iter().enumerate() {
            bs[i].set(b);
        }
    }
    ab
}

use super::blob_form_d1e::{
    copy_array_buffer_bytes as copy_ab_bytes, copy_uint8_view_bytes as copy_view_bytes,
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
    arr.set_index(scope, 0, tv.into());
    arr.set_index(scope, 1, a);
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
    let Ok(arr) = Local::<v8::Array>::try_from(node) else {
        return 0.0;
    };
    let tag = arr
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    match tag.as_str() {
        "n" => arr
            .get_index(scope, 1)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0),
        "nf" => {
            let k = arr
                .get_index(scope, 1)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            match k.as_str() {
                "NaN" => f64::NAN,
                "Inf" => f64::INFINITY,
                "-Inf" => f64::NEG_INFINITY,
                "-0" => -0.0,
                _ => 0.0,
            }
        }
        _ => 0.0,
    }
}

/// Serialize a live JS value into a JSON-safe V8 `[root, heap]` tuple.
pub(super) fn idb_serialize_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let seen = v8::Map::new(scope);
    let heap = v8::Array::new(scope, 0);
    let root = ser_rec(scope, global, value, seen, heap, 0);
    let out = v8::Array::new(scope, 2);
    out.set_index(scope, 0, root);
    out.set_index(scope, 1, heap.into());
    out.into()
}

fn alloc_heap_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Value>,
    seen: Local<'_, v8::Map>,
    heap: Local<'_, v8::Array>,
) -> (u32, Local<'s, v8::Value>) {
    let id = heap.length();
    let id_num = v8::Integer::new_from_unsigned(scope, id);
    let _ = seen.set(scope, obj, id_num.into());
    let nul = v8::null(scope);
    heap.set_index(scope, id, nul.into());
    let rref = tuple2(scope, "r", id_num.into());
    (id, rref.into())
}

fn is_ctor_instance(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    ctor_name: &str,
) -> bool {
    get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| val.instance_of(scope, c.into()))
        .unwrap_or(false)
}

const MAX_IDB_SER_DEPTH: usize = 128;

fn ser_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'_, v8::Value>,
    seen: Local<'_, v8::Map>,
    heap: Local<'_, v8::Array>,
    depth: usize,
) -> Local<'s, v8::Value> {
    if depth >= MAX_IDB_SER_DEPTH || value.is_undefined() {
        let a = v8::Array::new(scope, 1);
        let tv = v8_str(scope, "u");
        a.set_index(scope, 0, tv.into());
        return a.into();
    }
    if value.is_null() {
        let a = v8::Array::new(scope, 1);
        let tv = v8_str(scope, "l");
        a.set_index(scope, 0, tv.into());
        return a.into();
    }
    if value.is_boolean() {
        let bv = v8::Boolean::new(scope, value.boolean_value(scope));
        return tuple2(scope, "b", bv.into()).into();
    }
    if value.is_number() {
        let n = value.number_value(scope).unwrap_or(0.0);
        return encode_f64(scope, n).into();
    }
    if value.is_big_int() {
        let s = value.to_string(scope).unwrap_or_else(|| v8_str(scope, "0"));
        return tuple2(scope, "i", s.into()).into();
    }
    if value.is_string() {
        return tuple2(scope, "s", value).into();
    }
    if !value.is_object() {
        let a = v8::Array::new(scope, 1);
        let tv = v8_str(scope, "u");
        a.set_index(scope, 0, tv.into());
        return a.into();
    }

    if seen.has(scope, value).unwrap_or(false) {
        if let Some(id_v) = seen.get(scope, value) {
            return tuple2(scope, "r", id_v).into();
        }
    }

    let Ok(obj) = Local::<v8::Object>::try_from(value) else {
        let a = v8::Array::new(scope, 1);
        let tv = v8_str(scope, "u");
        a.set_index(scope, 0, tv.into());
        return a.into();
    };

    let (slot_id, ref_node) = alloc_heap_slot(scope, value, seen, heap);

    // ArrayBuffer
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(value) {
        let b64 = encode_base64(&copy_ab_bytes(ab));
        let bs = v8_str(scope, &b64);
        let node = tuple2(scope, "ab", bs.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // SharedArrayBuffer -> persist snapshot of bytes as ArrayBuffer
    if let Ok(sab) = Local::<v8::SharedArrayBuffer>::try_from(value) {
        let len = sab.byte_length();
        let bs_store = sab.get_backing_store();
        let mut bytes = Vec::with_capacity(len);
        for i in 0..len {
            bytes.push(bs_store[i].get());
        }
        let b64 = encode_base64(&bytes);
        let bs = v8_str(scope, &b64);
        let node = tuple2(scope, "ab", bs.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // ArrayBufferView (DataView / TypedArray)
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(value) {
        let off = view.byte_offset();
        let blen = view.byte_length();
        let buf_ref = if let Some(ab) = view.buffer(scope) {
            ser_rec(scope, global, ab.into(), seen, heap, depth + 1)
        } else {
            let bytes = copy_view_bytes(view);
            let ab = make_ab_from_bytes(scope, &bytes);
            ser_rec(scope, global, ab.into(), seen, heap, depth + 1)
        };
        if value.is_data_view() {
            let node = v8::Array::new(scope, 4);
            let tv = v8_str(scope, "dv");
            let ov = v8::Number::new(scope, off as f64);
            let lv = v8::Number::new(scope, blen as f64);
            node.set_index(scope, 0, tv.into());
            node.set_index(scope, 1, buf_ref);
            node.set_index(scope, 2, ov.into());
            node.set_index(scope, 3, lv.into());
            heap.set_index(scope, slot_id, node.into());
            return ref_node;
        }
        let ctor_obj =
            get_prop(scope, obj, "constructor").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let ctor_name = ctor_obj
            .and_then(|c| get_prop(scope, c, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "Uint8Array".to_string());
        let bpe = ctor_obj
            .and_then(|c| get_prop(scope, c, "BYTES_PER_ELEMENT"))
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(1)
            .max(1) as usize;
        let elem_len = blen / bpe;
        let node = v8::Array::new(scope, 5);
        let tv = v8_str(scope, "ta");
        let cn = v8_str(scope, &ctor_name);
        let ov = v8::Number::new(scope, off as f64);
        let elv = v8::Number::new(scope, elem_len as f64);
        node.set_index(scope, 0, tv.into());
        node.set_index(scope, 1, cn.into());
        node.set_index(scope, 2, buf_ref);
        node.set_index(scope, 3, ov.into());
        node.set_index(scope, 4, elv.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // File (check before Blob because File inherits from Blob)
    if is_ctor_instance(scope, global, value, "File") {
        let bytes = get_prop(scope, obj, "_bytes")
            .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
            .map(copy_view_bytes)
            .unwrap_or_default();
        let b64 = encode_base64(&bytes);
        let nm = get_prop(scope, obj, "name")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, ""));
        let tp = get_prop(scope, obj, "type")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, ""));
        let lm = get_prop(scope, obj, "lastModified")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let node = v8::Array::new(scope, 5);
        let tv = v8_str(scope, "fi");
        let bs = v8_str(scope, &b64);
        let lmv = v8::Number::new(scope, lm);
        node.set_index(scope, 0, tv.into());
        node.set_index(scope, 1, bs.into());
        node.set_index(scope, 2, nm.into());
        node.set_index(scope, 3, tp.into());
        node.set_index(scope, 4, lmv.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // Blob
    if is_ctor_instance(scope, global, value, "Blob") {
        let bytes = get_prop(scope, obj, "_bytes")
            .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
            .map(copy_view_bytes)
            .unwrap_or_default();
        let b64 = encode_base64(&bytes);
        let tp = get_prop(scope, obj, "type")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, ""));
        let node = v8::Array::new(scope, 3);
        let tv = v8_str(scope, "bl");
        let bs = v8_str(scope, &b64);
        node.set_index(scope, 0, tv.into());
        node.set_index(scope, 1, bs.into());
        node.set_index(scope, 2, tp.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // Date
    if let Ok(dt) = Local::<v8::Date>::try_from(value) {
        let ms_node = encode_f64(scope, dt.value_of());
        let node = tuple2(scope, "dt", ms_node.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // RegExp
    if let Ok(rx) = Local::<v8::RegExp>::try_from(value) {
        let src = rx.get_source(scope);
        let flags = get_prop(scope, obj, "flags")
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, ""));
        let node = v8::Array::new(scope, 3);
        let tv = v8_str(scope, "rx");
        node.set_index(scope, 0, tv.into());
        node.set_index(scope, 1, src.into());
        node.set_index(scope, 2, flags.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // Boxed primitives (Boolean, Number, String, BigInt)
    if value.is_boolean_object() {
        let b = call_method(scope, obj, "valueOf", &[]).is_some_and(|v| v.boolean_value(scope));
        let bv = v8::Boolean::new(scope, b);
        let node = tuple2(scope, "bo", bv.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }
    if value.is_number_object() {
        let n = call_method(scope, obj, "valueOf", &[])
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let nn = encode_f64(scope, n);
        let node = tuple2(scope, "no", nn.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }
    if value.is_string_object() {
        let sv = call_method(scope, obj, "valueOf", &[])
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, ""));
        let node = tuple2(scope, "so", sv.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }
    if value.is_big_int_object() {
        let bs = call_method(scope, obj, "valueOf", &[])
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, "0"));
        let node = tuple2(scope, "bio", bs.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // DOMException
    if is_ctor_instance(scope, global, value, "DOMException") {
        let msg = get_prop(scope, obj, "message")
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, ""));
        let nm = get_prop(scope, obj, "name")
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, "Error"));
        let node = v8::Array::new(scope, 3);
        let tv = v8_str(scope, "dx");
        node.set_index(scope, 0, tv.into());
        node.set_index(scope, 1, msg.into());
        node.set_index(scope, 2, nm.into());
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // Native Error
    if value.is_native_error() || is_ctor_instance(scope, global, value, "Error") {
        let nm_s = get_prop(scope, obj, "name")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "Error".to_string());
        let ctor_name = match nm_s.as_str() {
            "EvalError" | "RangeError" | "ReferenceError" | "SyntaxError" | "TypeError"
            | "URIError" => nm_s.as_str(),
            _ => "Error",
        };
        let mk = v8_str(scope, "message");
        let has_msg = obj.has_own_property(scope, mk.into()).unwrap_or(false);
        let msg = if has_msg {
            get_prop(scope, obj, "message")
                .and_then(|v| v.to_string(scope))
                .unwrap_or_else(|| v8_str(scope, ""))
        } else {
            v8_str(scope, "")
        };
        let stack_v = get_prop(scope, obj, "stack").unwrap_or_else(|| v8::undefined(scope).into());
        let stack_out: Local<v8::Value> = if stack_v.is_string() {
            stack_v
        } else {
            v8::null(scope).into()
        };
        let node = v8::Array::new(scope, 5);
        let tv = v8_str(scope, "er");
        let cn = v8_str(scope, ctor_name);
        let hm = v8::Boolean::new(scope, has_msg);
        node.set_index(scope, 0, tv.into());
        node.set_index(scope, 1, cn.into());
        node.set_index(scope, 2, hm.into());
        node.set_index(scope, 3, msg.into());
        node.set_index(scope, 4, stack_out);
        heap.set_index(scope, slot_id, node.into());
        return ref_node;
    }

    // Map
    if let Ok(mp) = Local::<v8::Map>::try_from(value) {
        let flat = mp.as_array(scope);
        let pairs = v8::Array::new(scope, (flat.length() / 2) as i32);
        let mut p_idx = 0u32;
        let mut i = 0u32;
        while i + 1 < flat.length() {
            if let (Some(k), Some(v)) = (flat.get_index(scope, i), flat.get_index(scope, i + 1)) {
                let sk = ser_rec(scope, global, k, seen, heap, depth + 1);
                let sv = ser_rec(scope, global, v, seen, heap, depth + 1);
                let pair = v8::Array::new(scope, 2);
                arr_def(scope, pair, 0, sk);
                arr_def(scope, pair, 1, sv);
                arr_def(scope, pairs, p_idx, pair.into());
                p_idx += 1;
            }
            i += 2;
        }
        let node = tuple2(scope, "mp", pairs.into());
        arr_def(scope, heap, slot_id, node.into());
        return ref_node;
    }

    // Set
    if let Ok(st) = Local::<v8::Set>::try_from(value) {
        let flat = st.as_array(scope);
        let items = v8::Array::new(scope, flat.length() as i32);
        for i in 0..flat.length() {
            if let Some(v) = flat.get_index(scope, i) {
                let sv = ser_rec(scope, global, v, seen, heap, depth + 1);
                arr_def(scope, items, i, sv);
            }
        }
        let node = tuple2(scope, "st", items.into());
        arr_def(scope, heap, slot_id, node.into());
        return ref_node;
    }

    // Array
    if let Ok(arr) = Local::<v8::Array>::try_from(value) {
        let len = arr.length();
        let props = v8::Array::new(scope, 0);
        if let Some(keys) = obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
            let mut out_i = 0u32;
            for i in 0..keys.length() {
                if let Some(k) = keys.get_index(scope, i) {
                    let ks = k.to_string(scope).unwrap_or_else(|| v8_str(scope, ""));
                    if let Some(v) = obj.get(scope, k) {
                        let sv = ser_rec(scope, global, v, seen, heap, depth + 1);
                        let pair = v8::Array::new(scope, 2);
                        arr_def(scope, pair, 0, ks.into());
                        arr_def(scope, pair, 1, sv);
                        arr_def(scope, props, out_i, pair.into());
                        out_i += 1;
                    }
                }
            }
        }
        let node = v8::Array::new(scope, 3);
        let tv = v8_str(scope, "ar");
        let lv = v8::Number::new(scope, len as f64);
        arr_def(scope, node, 0, tv.into());
        arr_def(scope, node, 1, lv.into());
        arr_def(scope, node, 2, props.into());
        arr_def(scope, heap, slot_id, node.into());
        return ref_node;
    }

    // Plain Object
    let props = v8::Array::new(scope, 0);
    if let Some(keys) = obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
        let mut out_i = 0u32;
        for i in 0..keys.length() {
            if let Some(k) = keys.get_index(scope, i) {
                let ks = k.to_string(scope).unwrap_or_else(|| v8_str(scope, ""));
                if let Some(v) = obj.get(scope, k) {
                    let sv = ser_rec(scope, global, v, seen, heap, depth + 1);
                    let pair = v8::Array::new(scope, 2);
                    arr_def(scope, pair, 0, ks.into());
                    arr_def(scope, pair, 1, sv);
                    arr_def(scope, props, out_i, pair.into());
                    out_i += 1;
                }
            }
        }
    }
    let node = tuple2(scope, "ob", props.into());
    arr_def(scope, heap, slot_id, node.into());
    ref_node
}

/// Deserialize a `[root, heap]` tuple produced by [`idb_serialize_value`] back into
/// live JS values in the current realm.
pub(super) fn idb_deserialize_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    encoded: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Ok(pair) = Local::<v8::Array>::try_from(encoded) else {
        return encoded;
    };
    let Some(root) = pair.get_index(scope, 0) else {
        return v8::undefined(scope).into();
    };
    let Some(heap) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return decode_val(scope, global, root, &[]);
    };

    const MAX_IDB_HEAP_NODES: usize = 1_000_000;
    let n = (heap.length() as usize).min(MAX_IDB_HEAP_NODES);
    let mut objs: Vec<Option<Local<'s, v8::Value>>> = vec![None; n];

    // Pass 1: Allocate non-view heap objects and container shells.
    for (idx, slot) in objs.iter_mut().enumerate() {
        let Some(node) = heap
            .get_index(scope, idx as u32)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let tag = node
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        *slot = match tag.as_str() {
            "ab" => {
                let b64 = node
                    .get_index(scope, 1)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let bytes = decode_base64_clean(&b64);
                Some(make_ab_from_bytes(scope, &bytes).into())
            }
            "fi" => {
                let b64 = node
                    .get_index(scope, 1)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let bytes = decode_base64_clean(&b64);
                let ab = make_ab_from_bytes(scope, &bytes);
                let u8a_opt = v8::Uint8Array::new(scope, ab, 0, bytes.len());
                u8a_opt.and_then(|u8a| {
                    let parts = v8::Array::new(scope, 1);
                    parts.set_index(scope, 0, u8a.into());
                    let nm = node
                        .get_index(scope, 2)
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    let tp = node
                        .get_index(scope, 3)
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    let lm = node
                        .get_index(scope, 4)
                        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
                    let opts = v8::Object::new(scope);
                    set_prop(scope, opts, "type", tp);
                    set_prop(scope, opts, "lastModified", lm);
                    get_prop(scope, global, "File")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                        .and_then(|c| c.new_instance(scope, &[parts.into(), nm, opts.into()]))
                        .map(Into::into)
                })
            }
            "bl" => {
                let b64 = node
                    .get_index(scope, 1)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let bytes = decode_base64_clean(&b64);
                let ab = make_ab_from_bytes(scope, &bytes);
                let u8a_opt = v8::Uint8Array::new(scope, ab, 0, bytes.len());
                u8a_opt.and_then(|u8a| {
                    let parts = v8::Array::new(scope, 1);
                    parts.set_index(scope, 0, u8a.into());
                    let tp = node
                        .get_index(scope, 2)
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    let opts = v8::Object::new(scope);
                    set_prop(scope, opts, "type", tp);
                    get_prop(scope, global, "Blob")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                        .and_then(|c| c.new_instance(scope, &[parts.into(), opts.into()]))
                        .map(Into::into)
                })
            }
            "dt" => {
                let ms = node
                    .get_index(scope, 1)
                    .map(|v| decode_f64(scope, v))
                    .unwrap_or(0.0);
                v8::Date::new(scope, ms).map(Into::into)
            }
            "rx" => {
                let src = node
                    .get_index(scope, 1)
                    .unwrap_or_else(|| v8_str(scope, "").into());
                let flags = node
                    .get_index(scope, 2)
                    .unwrap_or_else(|| v8_str(scope, "").into());
                get_prop(scope, global, "RegExp")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[src, flags]))
                    .map(Into::into)
            }
            "bo" => {
                let b = node
                    .get_index(scope, 1)
                    .is_some_and(|v| v.boolean_value(scope));
                let bv = v8::Boolean::new(scope, b);
                get_prop(scope, global, "Boolean")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[bv.into()]))
                    .map(Into::into)
            }
            "no" => {
                let num = node
                    .get_index(scope, 1)
                    .map(|v| decode_f64(scope, v))
                    .unwrap_or(0.0);
                let nv = v8::Number::new(scope, num);
                get_prop(scope, global, "Number")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[nv.into()]))
                    .map(Into::into)
            }
            "so" => {
                let s = node
                    .get_index(scope, 1)
                    .and_then(|v| v.to_string(scope))
                    .unwrap_or_else(|| v8_str(scope, ""));
                get_prop(scope, global, "String")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[s.into()]))
                    .map(Into::into)
            }
            "bio" => {
                let s = node
                    .get_index(scope, 1)
                    .unwrap_or_else(|| v8_str(scope, "0").into());
                let bi = call_global(scope, global, "BigInt", &[s])
                    .unwrap_or_else(|| v8::BigInt::new_from_i64(scope, 0).into());
                call_global(scope, global, "Object", &[bi])
            }
            "dx" => {
                let msg = node
                    .get_index(scope, 1)
                    .unwrap_or_else(|| v8_str(scope, "").into());
                let nm = node
                    .get_index(scope, 2)
                    .unwrap_or_else(|| v8_str(scope, "Error").into());
                get_prop(scope, global, "DOMException")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[msg, nm]))
                    .map(Into::into)
            }
            "er" => {
                let cn = node
                    .get_index(scope, 1)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| "Error".to_string());
                let has_msg = node
                    .get_index(scope, 2)
                    .is_some_and(|v| v.boolean_value(scope));
                let msg = node
                    .get_index(scope, 3)
                    .unwrap_or_else(|| v8_str(scope, "").into());
                let stack_v = node
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::null(scope).into());
                let ctor = get_prop(scope, global, &cn)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .or_else(|| {
                        get_prop(scope, global, "Error")
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    });
                ctor.and_then(|c| {
                    let inst = if has_msg {
                        c.new_instance(scope, &[msg])?
                    } else {
                        c.new_instance(scope, &[])?
                    };
                    if stack_v.is_string() {
                        set_prop(scope, inst, "stack", stack_v);
                    }
                    Some(inst.into())
                })
            }
            "mp" => Some(v8::Map::new(scope).into()),
            "st" => Some(v8::Set::new(scope).into()),
            "ar" => {
                let len = node
                    .get_index(scope, 1)
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let arr = v8::Array::new(scope, 0);
                let lv = v8::Number::new(scope, len as f64);
                set_prop(scope, arr.into(), "length", lv.into());
                Some(arr.into())
            }
            "ob" => Some(v8::Object::new(scope).into()),
            _ => None,
        };
    }

    // Pass 2: Allocate DataView / TypedArray nodes referencing ArrayBuffers from Pass 1.
    for idx in 0..n {
        if objs[idx].is_some() {
            continue;
        }
        let Some(node) = heap
            .get_index(scope, idx as u32)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let tag = node
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        match tag.as_str() {
            "dv" => {
                let Some(buf_node) = node.get_index(scope, 1) else {
                    continue;
                };
                let buf = decode_val(scope, global, buf_node, &objs);
                let off = node
                    .get_index(scope, 2)
                    .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
                let blen = node
                    .get_index(scope, 3)
                    .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
                objs[idx] = get_prop(scope, global, "DataView")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[buf, off, blen]))
                    .map(Into::into);
            }
            "ta" => {
                let cn = node
                    .get_index(scope, 1)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| "Uint8Array".to_string());
                let Some(buf_node) = node.get_index(scope, 2) else {
                    continue;
                };
                let buf = decode_val(scope, global, buf_node, &objs);
                let off = node
                    .get_index(scope, 3)
                    .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
                let elen = node
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
                objs[idx] = get_prop(scope, global, &cn)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[buf, off, elen]))
                    .map(Into::into);
            }
            _ => {}
        }
    }

    // Pass 3: Populate Map / Set / Array / Object children (cycle-safe).
    for (idx, slot) in objs.iter().enumerate() {
        let Some(target) = *slot else {
            continue;
        };
        let Some(node) = heap
            .get_index(scope, idx as u32)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let tag = node
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        match tag.as_str() {
            "mp" => {
                if let (Ok(mp), Some(pairs)) = (
                    Local::<v8::Map>::try_from(target),
                    node.get_index(scope, 1)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
                ) {
                    for i in 0..pairs.length() {
                        if let Some(p) = pairs
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            if let (Some(kn), Some(vn)) =
                                (p.get_index(scope, 0), p.get_index(scope, 1))
                            {
                                let k = decode_val(scope, global, kn, &objs);
                                let v = decode_val(scope, global, vn, &objs);
                                let _ = mp.set(scope, k, v);
                            }
                        }
                    }
                }
            }
            "st" => {
                if let (Ok(st), Some(items)) = (
                    Local::<v8::Set>::try_from(target),
                    node.get_index(scope, 1)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
                ) {
                    for i in 0..items.length() {
                        if let Some(vn) = items.get_index(scope, i) {
                            let v = decode_val(scope, global, vn, &objs);
                            let _ = st.add(scope, v);
                        }
                    }
                }
            }
            "ar" => {
                if let (Ok(obj), Some(props)) = (
                    Local::<v8::Object>::try_from(target),
                    node.get_index(scope, 2)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
                ) {
                    for i in 0..props.length() {
                        if let Some(p) = props
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            if let (Some(k), Some(vn)) =
                                (p.get_index(scope, 0), p.get_index(scope, 1))
                            {
                                if let Some(ks) = k.to_string(scope) {
                                    let v = decode_val(scope, global, vn, &objs);
                                    let kn: Local<v8::Name> = ks.into();
                                    let _ = obj.create_data_property(scope, kn, v);
                                }
                            }
                        }
                    }
                }
            }
            "ob" => {
                if let (Ok(obj), Some(props)) = (
                    Local::<v8::Object>::try_from(target),
                    node.get_index(scope, 1)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
                ) {
                    for i in 0..props.length() {
                        if let Some(p) = props
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            if let (Some(k), Some(vn)) =
                                (p.get_index(scope, 0), p.get_index(scope, 1))
                            {
                                if let Some(ks) = k.to_string(scope) {
                                    let v = decode_val(scope, global, vn, &objs);
                                    let kn: Local<v8::Name> = ks.into();
                                    let _ = obj.create_data_property(scope, kn, v);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    decode_val(scope, global, root, &objs)
}

fn decode_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Value>,
    objs: &[Option<Local<'s, v8::Value>>],
) -> Local<'s, v8::Value> {
    let Ok(arr) = Local::<v8::Array>::try_from(node) else {
        return node;
    };
    let tag = arr
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    match tag.as_str() {
        "u" => v8::undefined(scope).into(),
        "l" => v8::null(scope).into(),
        "b" => {
            let b = arr
                .get_index(scope, 1)
                .is_some_and(|v| v.boolean_value(scope));
            v8::Boolean::new(scope, b).into()
        }
        "n" | "nf" => {
            let n = decode_f64(scope, node);
            v8::Number::new(scope, n).into()
        }
        "i" => {
            let s = arr
                .get_index(scope, 1)
                .unwrap_or_else(|| v8_str(scope, "0").into());
            call_global(scope, global, "BigInt", &[s])
                .unwrap_or_else(|| v8::BigInt::new_from_i64(scope, 0).into())
        }
        "s" => arr
            .get_index(scope, 1)
            .unwrap_or_else(|| v8_str(scope, "").into()),
        "r" => {
            let idx = arr
                .get_index(scope, 1)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(u32::MAX) as usize;
            objs.get(idx)
                .and_then(|o| *o)
                .unwrap_or_else(|| v8::undefined(scope).into())
        }
        _ => {
            // Legacy/fallback if a bare primitive or JSON object was encountered
            let _ = call_method;
            node
        }
    }
}
