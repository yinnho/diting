//! Single canonical [`WirePayload`] → V8 cycle-safe graph decoder.

use v8::{Local, ValueDeserializerHelper};

use super::{
    MAX_WIRE_BYTES, MAX_WIRE_DEPTH, MAX_WIRE_NODES, NodeId, ScDeserializerDelegate, WireNode,
    WirePayload, WireVal, get_ctor, get_ctor_obj, make_ab_from_bytes, make_wtf16, throw_range_err,
};
use crate::webidl::core::convert::new_dom_exception;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::storage::opfs;
use crate::webidl::streams::message_port;
use crate::webidl::worker::clone_helpers::mint_image_bitmap_dims;

pub(super) fn deserialize_wire_value_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    payload: WirePayload,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Array>)> {
    if payload.nodes.len() > MAX_WIRE_NODES || payload.approx_bytes() > MAX_WIRE_BYTES {
        return None;
    }
    let mut rx_ports: Vec<Local<'s, v8::Object>> = Vec::with_capacity(payload.ports.len());
    for ep in &payload.ports {
        rx_ports.push(message_port::materialize_cross_thread_port(
            scope,
            global,
            ep.clone(),
        )?);
    }
    let mut rx_stream_ports: Vec<Local<'s, v8::Object>> =
        Vec::with_capacity(payload.stream_ports.len());
    for ep in &payload.stream_ports {
        rx_stream_ports.push(message_port::materialize_cross_thread_port(
            scope,
            global,
            ep.clone(),
        )?);
    }
    let root_val = decode_payload(
        scope,
        global,
        &payload,
        &rx_ports,
        &rx_stream_ports,
        &[],
        MAX_WIRE_DEPTH,
    )?;
    let ports_arr = v8::Array::new(scope, rx_ports.len() as i32);
    for (i, p) in rx_ports.iter().enumerate() {
        ports_arr.set_index(scope, i as u32, (*p).into());
    }
    Some((root_val, ports_arr))
}

#[allow(clippy::too_many_arguments)] // Structured-clone wire decoder passing V8 scope, payload, and transferables
pub(super) fn decode_payload<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    payload: &WirePayload,
    rx_ports: &[Local<'s, v8::Object>],
    rx_stream_ports: &[Local<'s, v8::Object>],
    opaque: &[Local<'s, v8::Value>],
    max_depth: usize,
) -> Option<Local<'s, v8::Value>> {
    decode_payload_opts(
        scope,
        global,
        payload,
        rx_ports,
        rx_stream_ports,
        opaque,
        max_depth,
        false,
    )
}

#[allow(clippy::too_many_arguments)] // Structured-clone wire decoder with stack-stripping option
pub(super) fn decode_payload_opts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    payload: &WirePayload,
    rx_ports: &[Local<'s, v8::Object>],
    rx_stream_ports: &[Local<'s, v8::Object>],
    opaque: &[Local<'s, v8::Value>],
    max_depth: usize,
    strip_error_stacks: bool,
) -> Option<Local<'s, v8::Value>> {
    let mut built: Vec<Option<Local<'s, v8::Value>>> = vec![None; payload.nodes.len()];
    decode_val(
        scope,
        global,
        &payload.root,
        &payload.nodes,
        rx_ports,
        rx_stream_ports,
        opaque,
        &mut built,
        0,
        max_depth,
        strip_error_stacks,
    )
}

#[allow(clippy::too_many_arguments)] // Recursive structured-clone value decoder carrying memo table and transfer maps
fn decode_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: &WireVal,
    nodes: &[WireNode],
    rx_ports: &[Local<'s, v8::Object>],
    rx_stream_ports: &[Local<'s, v8::Object>],
    opaque: &[Local<'s, v8::Value>],
    built: &mut [Option<Local<'s, v8::Value>>],
    depth: usize,
    max_depth: usize,
    strip_error_stacks: bool,
) -> Option<Local<'s, v8::Value>> {
    if depth >= max_depth {
        throw_range_err(scope, "Maximum call stack size exceeded");
        return None;
    }
    match val {
        WireVal::Undefined => Some(v8::undefined(scope).into()),
        WireVal::Null => Some(v8::null(scope).into()),
        WireVal::Bool(b) => Some(v8::Boolean::new(scope, *b).into()),
        WireVal::Number(n) => Some(v8::Number::new(scope, *n).into()),
        WireVal::BigInt { sign_bit, words } => {
            if words.is_empty() {
                Some(v8::BigInt::new_from_u64(scope, 0).into())
            } else {
                v8::BigInt::new_from_words(scope, *sign_bit, words).map(Into::into)
            }
        }
        WireVal::Str(units) => Some(make_wtf16(scope, units).into()),
        WireVal::Node(id) => decode_node(
            scope,
            global,
            *id,
            nodes,
            rx_ports,
            rx_stream_ports,
            opaque,
            built,
            depth,
            max_depth,
            strip_error_stacks,
        ),
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)] // Leaf structured-clone node decoder carrying V8 scope, global, and transfer maps
fn decode_leaf_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    id: NodeId,
    node: &WireNode,
    nodes: &[WireNode],
    rx_ports: &[Local<'s, v8::Object>],
    rx_stream_ports: &[Local<'s, v8::Object>],
    opaque: &[Local<'s, v8::Value>],
    built: &mut [Option<Local<'s, v8::Value>>],
    depth: usize,
    max_depth: usize,
    strip_error_stacks: bool,
) -> Option<Local<'s, v8::Value>> {
    let inst: Local<v8::Value> = match node {
        WireNode::ArrayBuffer(bytes) => make_ab_from_bytes(scope, bytes).into(),
        WireNode::SharedArrayBuffer(store) => {
            if !crate::webidl::core::v8_util::prop_bool(scope, global, "crossOriginIsolated") {
                return None;
            }
            v8::SharedArrayBuffer::with_backing_store(scope, store).into()
        }
        WireNode::ResizableArrayBuffer(v8_bytes) => {
            let ctx = scope.get_current_context();
            let deser =
                v8::ValueDeserializer::new(scope, Box::new(ScDeserializerDelegate), v8_bytes);
            deser.read_header(ctx)?;
            deser.read_value(ctx)?
        }
        WireNode::TypedArray {
            kind,
            buf_node,
            byte_offset,
            elem_len,
        } => {
            let buf_v = decode_node(
                scope,
                global,
                *buf_node,
                nodes,
                rx_ports,
                rx_stream_ports,
                opaque,
                built,
                depth + 1,
                max_depth,
                strip_error_stacks,
            )?;
            let ctor = get_ctor(scope, global, kind.ctor_name())?;
            let off_v = v8::Number::new(scope, *byte_offset as f64);
            let len_v = v8::Number::new(scope, *elem_len as f64);
            ctor.new_instance(scope, &[buf_v, off_v.into(), len_v.into()])?
                .into()
        }
        WireNode::DataView {
            buf_node,
            byte_offset,
            byte_len,
        } => {
            let buf_v = decode_node(
                scope,
                global,
                *buf_node,
                nodes,
                rx_ports,
                rx_stream_ports,
                opaque,
                built,
                depth + 1,
                max_depth,
                strip_error_stacks,
            )?;
            let ctor = get_ctor(scope, global, "DataView")?;
            let off_v = v8::Number::new(scope, *byte_offset as f64);
            let len_v = v8::Number::new(scope, *byte_len as f64);
            ctor.new_instance(scope, &[buf_v, off_v.into(), len_v.into()])?
                .into()
        }
        WireNode::ResizableView { buf_node, v8_bytes } => {
            let buf_v = decode_node(
                scope,
                global,
                *buf_node,
                nodes,
                rx_ports,
                rx_stream_ports,
                opaque,
                built,
                depth + 1,
                max_depth,
                strip_error_stacks,
            )?;
            let ab = Local::<v8::ArrayBuffer>::try_from(buf_v).ok()?;
            let ctx = scope.get_current_context();
            let deser =
                v8::ValueDeserializer::new(scope, Box::new(ScDeserializerDelegate), v8_bytes);
            deser.read_header(ctx)?;
            deser.transfer_array_buffer(0, ab);
            deser.read_value(ctx)?
        }
        WireNode::BoxedBool(b) => {
            let bv = v8::Boolean::new(scope, *b);
            get_ctor(scope, global, "Boolean")?
                .new_instance(scope, &[bv.into()])?
                .into()
        }
        WireNode::BoxedNumber(n) => {
            let nv = v8::Number::new(scope, *n);
            get_ctor(scope, global, "Number")?
                .new_instance(scope, &[nv.into()])?
                .into()
        }
        WireNode::BoxedString(units) => {
            let sv = make_wtf16(scope, units);
            get_ctor(scope, global, "String")?
                .new_instance(scope, &[sv.into()])?
                .into()
        }
        WireNode::BoxedBigInt { sign_bit, words } => {
            let bi: Local<v8::Value> = if words.is_empty() {
                v8::BigInt::new_from_u64(scope, 0).into()
            } else {
                v8::BigInt::new_from_words(scope, *sign_bit, words)?.into()
            };
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            get_ctor(scope, global, "Object")?.call(scope, undef, &[bi])?
        }
        WireNode::Date(ms) => v8::Date::new(scope, *ms)?.into(),
        WireNode::RegExp { source, flags } => {
            let sv = make_wtf16(scope, source);
            let fv = v8_str(scope, flags);
            get_ctor(scope, global, "RegExp")?
                .new_instance(scope, &[sv.into(), fv.into()])?
                .into()
        }
        WireNode::Blob { bytes, mime } => {
            let ab = make_ab_from_bytes(scope, bytes);
            let u8a = v8::Uint8Array::new(scope, ab, 0, bytes.len())?;
            let parts = v8::Array::new_with_elements(scope, &[u8a.into()]);
            let opts = v8::Object::new(scope);
            let mv = v8_str(scope, mime);
            set_prop(scope, opts, "type", mv.into());
            get_ctor(scope, global, "Blob")?
                .new_instance(scope, &[parts.into(), opts.into()])?
                .into()
        }
        WireNode::File {
            bytes,
            mime,
            name,
            last_modified,
        } => {
            let ab = make_ab_from_bytes(scope, bytes);
            let u8a = v8::Uint8Array::new(scope, ab, 0, bytes.len())?;
            let parts = v8::Array::new_with_elements(scope, &[u8a.into()]);
            let nm = make_wtf16(scope, name);
            let opts = v8::Object::new(scope);
            let mv = v8_str(scope, mime);
            let lmv = v8::Number::new(scope, *last_modified);
            set_prop(scope, opts, "type", mv.into());
            set_prop(scope, opts, "lastModified", lmv.into());
            get_ctor(scope, global, "File")?
                .new_instance(scope, &[parts.into(), nm.into(), opts.into()])?
                .into()
        }
        WireNode::ImageData {
            width,
            height,
            data,
        } => {
            let ab = make_ab_from_bytes(scope, data);
            let u8c = v8::Uint8ClampedArray::new(scope, ab, 0, data.len())?;
            let wv = v8::Integer::new_from_unsigned(scope, *width);
            let hv = v8::Integer::new_from_unsigned(scope, *height);
            get_ctor(scope, global, "ImageData")?
                .new_instance(scope, &[u8c.into(), wv.into(), hv.into()])?
                .into()
        }
        WireNode::ImageBitmap {
            width,
            height,
            rgba,
        } => {
            let bmp = mint_image_bitmap_dims(scope, global, *width, *height)?;
            super::extra::attach_image_bitmap_rgba(scope, bmp, rgba.as_ref());
            bmp.into()
        }
        WireNode::WasmModule => return None,
        WireNode::CryptoKey {
            key_type,
            extractable,
            algorithm_json,
            usages,
            material,
        } => super::extra::decode_crypto_key(
            scope,
            global,
            key_type,
            *extractable,
            algorithm_json,
            usages,
            material,
        )?,
        WireNode::OffscreenCanvas { width, height } => {
            let wv = v8::Number::new(scope, *width);
            let hv = v8::Number::new(scope, *height);
            get_ctor(scope, global, "OffscreenCanvas")?
                .new_instance(scope, &[wv.into(), hv.into()])?
                .into()
        }
        WireNode::DomRect {
            readonly,
            x,
            y,
            width,
            height,
        } => {
            let ctor_name = if *readonly {
                "DOMRectReadOnly"
            } else {
                "DOMRect"
            };
            let xv = v8::Number::new(scope, *x);
            let yv = v8::Number::new(scope, *y);
            let wv = v8::Number::new(scope, *width);
            let hv = v8::Number::new(scope, *height);
            get_ctor(scope, global, ctor_name)?
                .new_instance(scope, &[xv.into(), yv.into(), wv.into(), hv.into()])?
                .into()
        }
        WireNode::DomPoint {
            readonly,
            x,
            y,
            z,
            w,
        } => {
            let ctor_name = if *readonly {
                "DOMPointReadOnly"
            } else {
                "DOMPoint"
            };
            let xv = v8::Number::new(scope, *x);
            let yv = v8::Number::new(scope, *y);
            let zv = v8::Number::new(scope, *z);
            let wv = v8::Number::new(scope, *w);
            get_ctor(scope, global, ctor_name)?
                .new_instance(scope, &[xv.into(), yv.into(), zv.into(), wv.into()])?
                .into()
        }
        WireNode::DomMatrix {
            readonly,
            is_2d,
            values,
        } => {
            let ctor_name = if *readonly {
                "DOMMatrixReadOnly"
            } else {
                "DOMMatrix"
            };
            let arr = if *is_2d {
                let elems: [Local<v8::Value>; 6] = [
                    v8::Number::new(scope, values[0]).into(),
                    v8::Number::new(scope, values[1]).into(),
                    v8::Number::new(scope, values[4]).into(),
                    v8::Number::new(scope, values[5]).into(),
                    v8::Number::new(scope, values[12]).into(),
                    v8::Number::new(scope, values[13]).into(),
                ];
                v8::Array::new_with_elements(scope, &elems)
            } else {
                let elems: Vec<Local<v8::Value>> = values
                    .iter()
                    .map(|&x| v8::Number::new(scope, x).into())
                    .collect();
                v8::Array::new_with_elements(scope, &elems)
            };
            get_ctor(scope, global, ctor_name)?
                .new_instance(scope, &[arr.into()])?
                .into()
        }
        WireNode::DomException { name, message } => {
            let msg_str = String::from_utf16_lossy(message);
            if let Some(ctor) = get_ctor(scope, global, "DOMException") {
                let mv = v8_str(scope, &msg_str);
                let nv = v8_str(scope, name);
                ctor.new_instance(scope, &[mv.into(), nv.into()])
                    .map(Into::into)
                    .unwrap_or_else(|| new_dom_exception(scope, &msg_str, name))
            } else {
                new_dom_exception(scope, &msg_str, name)
            }
        }
        WireNode::OpfsHandle { origin, path, kind } => {
            opfs::mint_opfs_handle_value(scope, global, origin, path, kind)?
        }
        WireNode::TransferredPort(port_idx) => (*rx_ports.get(*port_idx)?).into(),
        WireNode::TransferredReadableStream(rs_idx) => {
            let rx_p = *rx_stream_ports.get(*rs_idx)?;
            super::stream_transfer::setup_cross_realm_transform_readable(scope, global, rx_p)?
                .into()
        }
        WireNode::TransferredWritableStream(ws_idx) => {
            let rx_p = *rx_stream_ports.get(*ws_idx)?;
            super::stream_transfer::setup_cross_realm_transform_writable(scope, global, rx_p)?
                .into()
        }
        WireNode::TransferredTransformStream(r_idx, w_idx) => {
            let rx_r = *rx_stream_ports.get(*r_idx)?;
            let rx_w = *rx_stream_ports.get(*w_idx)?;
            super::stream_transfer::materialize_transferred_transform_stream(
                scope, global, rx_r, rx_w,
            )?
            .into()
        }
        WireNode::InRealmOpaque(slot_idx) => *opaque.get(*slot_idx)?,
        _ => return None,
    };
    built[id] = Some(inst);
    Some(inst)
}

#[allow(clippy::too_many_arguments)] // Recursive structured-clone node decoder carrying graph memo and depth state
fn decode_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    id: NodeId,
    nodes: &[WireNode],
    rx_ports: &[Local<'s, v8::Object>],
    rx_stream_ports: &[Local<'s, v8::Object>],
    opaque: &[Local<'s, v8::Value>],
    built: &mut [Option<Local<'s, v8::Value>>],
    depth: usize,
    max_depth: usize,
    strip_error_stacks: bool,
) -> Option<Local<'s, v8::Value>> {
    if depth >= max_depth {
        throw_range_err(scope, "Maximum call stack size exceeded");
        return None;
    }
    if let Some(existing) = built.get(id).and_then(|slot| *slot) {
        return Some(existing);
    }
    let node = nodes.get(id)?;
    match node {
        WireNode::FileList { items } => {
            let arr = v8::Array::new(scope, items.len() as i32);
            for (i, item_wire) in items.iter().enumerate() {
                let iv = decode_val(
                    scope,
                    global,
                    item_wire,
                    nodes,
                    rx_ports,
                    rx_stream_ports,
                    opaque,
                    built,
                    depth + 1,
                    max_depth,
                    strip_error_stacks,
                )?;
                arr.set_index(scope, i as u32, iv);
            }
            let mk_fl = get_ctor(scope, global, "_makeFileList")?;
            let copy = mk_fl.call(scope, global.into(), &[arr.into()])?;
            built[id] = Some(copy);
            Some(copy)
        }
        WireNode::ToolExecutionError { message, cause } => {
            // [Exposed=Window, SecureContext]: fail deserialization in Workers
            // (fires `messageerror`) or non-secure contexts.
            if get_ctor_obj(scope, global, "ToolExecutionError").is_none()
                || get_prop(scope, global, "isSecureContext").is_some_and(|v| v.is_false())
            {
                return None;
            }
            let msg_s = make_wtf16(scope, message);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let tee_obj = crate::webidl::dom::webmcp_api::make_tool_execution_error_v8_str(
                scope, global, msg_s, undef,
            )?;
            let tee_v: Local<v8::Value> = tee_obj.into();
            built[id] = Some(tee_v);
            let cause_v = decode_val(
                scope,
                global,
                cause,
                nodes,
                rx_ports,
                rx_stream_ports,
                opaque,
                built,
                depth + 1,
                max_depth,
                strip_error_stacks,
            )?;
            crate::webidl::dom::webmcp_api::set_tee_cause(scope, tee_obj, cause_v);
            Some(tee_v)
        }
        WireNode::Error {
            ctor,
            has_message,
            message,
            stack,
            cause,
        } => {
            let ctor_fn =
                get_ctor(scope, global, ctor).or_else(|| get_ctor(scope, global, "Error"))?;
            let err_obj = if *has_message {
                let ms = make_wtf16(scope, message);
                ctor_fn.new_instance(scope, &[ms.into()])?
            } else {
                ctor_fn.new_instance(scope, &[])?
            };
            let err_v: Local<v8::Value> = err_obj.into();
            built[id] = Some(err_v);
            if strip_error_stacks {
                let sk = v8_str(scope, "stack");
                let _ = err_obj.delete(scope, sk.into());
            } else if let Some(st_units) = stack {
                let sk = v8_str(scope, "stack");
                let sv = make_wtf16(scope, st_units);
                let mut d = v8::PropertyDescriptor::new_from_value_writable(sv.into(), true);
                d.set_enumerable(false);
                d.set_configurable(true);
                let _ = err_obj.define_property(scope, sk.into(), &d);
            }
            if let Some(c_wire) = cause {
                let cv = decode_val(
                    scope,
                    global,
                    c_wire,
                    nodes,
                    rx_ports,
                    rx_stream_ports,
                    opaque,
                    built,
                    depth + 1,
                    max_depth,
                    strip_error_stacks,
                )?;
                let ck = v8_str(scope, "cause");
                let mut d = v8::PropertyDescriptor::new_from_value_writable(cv, true);
                d.set_enumerable(false);
                d.set_configurable(true);
                let _ = err_obj.define_property(scope, ck.into(), &d);
            }
            Some(err_v)
        }
        WireNode::Array { len, entries } => {
            let arr = v8::Array::new(scope, 0);
            if *len > 0 {
                let len_k = v8_str(scope, "length");
                let len_v = v8::Integer::new_from_unsigned(scope, *len);
                let _ = arr.set(scope, len_k.into(), len_v.into());
            }
            let arr_v: Local<v8::Value> = arr.into();
            built[id] = Some(arr_v);
            for (k_wire, v_wire) in entries {
                let kv = decode_val(
                    scope,
                    global,
                    k_wire,
                    nodes,
                    rx_ports,
                    rx_stream_ports,
                    opaque,
                    built,
                    depth + 1,
                    max_depth,
                    strip_error_stacks,
                )?;
                let vv = decode_val(
                    scope,
                    global,
                    v_wire,
                    nodes,
                    rx_ports,
                    rx_stream_ports,
                    opaque,
                    built,
                    depth + 1,
                    max_depth,
                    strip_error_stacks,
                )?;
                if let WireVal::Number(idx_f) = k_wire {
                    let ks = v8_str(scope, &(*idx_f as u32).to_string());
                    let _ = arr.create_data_property(scope, ks.into(), vv);
                } else if let Some(ks) = kv.to_string(scope) {
                    let _ = arr.create_data_property(scope, ks.into(), vv);
                } else {
                    let _ = arr.set(scope, kv, vv);
                }
            }
            Some(arr_v)
        }
        WireNode::Object { props } => {
            let obj = v8::Object::new(scope);
            let obj_v: Local<v8::Value> = obj.into();
            built[id] = Some(obj_v);
            for (k_units, v_wire) in props {
                let kv = make_wtf16(scope, k_units);
                let vv = decode_val(
                    scope,
                    global,
                    v_wire,
                    nodes,
                    rx_ports,
                    rx_stream_ports,
                    opaque,
                    built,
                    depth + 1,
                    max_depth,
                    strip_error_stacks,
                )?;
                let _ = obj.create_data_property(scope, kv.into(), vv);
            }
            Some(obj_v)
        }
        WireNode::Map { entries } => {
            let m = v8::Map::new(scope);
            let mv: Local<v8::Value> = m.into();
            built[id] = Some(mv);
            for (k_wire, v_wire) in entries {
                let kv = decode_val(
                    scope,
                    global,
                    k_wire,
                    nodes,
                    rx_ports,
                    rx_stream_ports,
                    opaque,
                    built,
                    depth + 1,
                    max_depth,
                    strip_error_stacks,
                )?;
                let vv = decode_val(
                    scope,
                    global,
                    v_wire,
                    nodes,
                    rx_ports,
                    rx_stream_ports,
                    opaque,
                    built,
                    depth + 1,
                    max_depth,
                    strip_error_stacks,
                )?;
                let _ = m.set(scope, kv, vv);
            }
            Some(mv)
        }
        WireNode::Set { items } => {
            let s = v8::Set::new(scope);
            let sv: Local<v8::Value> = s.into();
            built[id] = Some(sv);
            for item_wire in items {
                let iv = decode_val(
                    scope,
                    global,
                    item_wire,
                    nodes,
                    rx_ports,
                    rx_stream_ports,
                    opaque,
                    built,
                    depth + 1,
                    max_depth,
                    strip_error_stacks,
                )?;
                let _ = s.add(scope, iv);
            }
            Some(sv)
        }
        other => decode_leaf_node(
            scope,
            global,
            id,
            other,
            nodes,
            rx_ports,
            rx_stream_ports,
            opaque,
            built,
            depth,
            max_depth,
            strip_error_stacks,
        ),
    }
}
