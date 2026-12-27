//! Single canonical V8 → [`WirePayload`] graph encoder & transfer-list parser.

use std::sync::Arc;
use v8::{Local, ValueDeserializerHelper, ValueSerializerHelper};

use super::decode::{decode_payload, decode_payload_opts};
use super::extra::{parse_transfer_list, read_image_bitmap_rgba};
use super::{
    CrossRealmCloneFail, MAX_IN_REALM_DEPTH, MAX_WIRE_BYTES, MAX_WIRE_DEPTH, MAX_WIRE_NODES,
    NodeId, ScDeserializerDelegate, ScSabSerializerDelegate, ScSerializerDelegate, TypedArrayKind,
    WireNode, WirePayload, WireVal, copy_ab_bytes, get_ctor, get_ctor_obj, read_wtf16,
    throw_range_err,
};
use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::core::v8_util::{as_fn, as_obj, priv_get_obj, prop_bool, prop_f64, prop_u32};
use crate::webidl::dom::event_hooks::is_instance_of_ctor;
use crate::webidl::fetch::blob_form::{call_method, get_prop, v8_str};
use crate::webidl::storage::opfs;
use crate::webidl::streams::message_port;
use crate::webidl::streams::streams_core::{rs_rec_priv, ts_pair_of, ws_stream_rec};
use crate::webidl::worker::clone_helpers::{
    PRIV_IB_DETACHED, neuter_image_bitmap, neuter_offscreen_canvas,
};
use crate::webidl::worker::worker_net;

#[derive(Clone, Copy, PartialEq, Eq)]
enum EncodeMode {
    CrossIsolate,
    InRealm,
    Storage,
}

fn is_ab_resizable(scope: &mut v8::PinScope<'_, '_>, ab: Local<'_, v8::ArrayBuffer>) -> bool {
    get_prop(scope, ab.into(), "resizable").is_some_and(|v| v.boolean_value(scope))
}

struct WireEncoder<'s> {
    nodes: Vec<WireNode>,
    opaque: Vec<Local<'s, v8::Value>>,
    total_bytes: usize,
    mode: EncodeMode,
    api: &'static str,
    max_depth: usize,
    has_wasm_module: bool,
    has_opfs_handle: bool,
}

impl<'s> WireEncoder<'s> {
    fn new(mode: EncodeMode, api: &'static str) -> Self {
        Self {
            nodes: Vec::new(),
            opaque: Vec::new(),
            total_bytes: 0,
            mode,
            api,
            max_depth: if mode == EncodeMode::InRealm {
                MAX_IN_REALM_DEPTH
            } else {
                MAX_WIRE_DEPTH
            },
            has_wasm_module: false,
            has_opfs_handle: false,
        }
    }

    fn charge_bytes(&mut self, scope: &mut v8::PinScope<'_, '_>, add: usize) -> Option<()> {
        let next = self.total_bytes.saturating_add(add);
        if next > MAX_WIRE_BYTES {
            if self.mode != EncodeMode::Storage {
                throw_range_err(
                    scope,
                    &format!(
                        "Failed to execute '{}': Serialized payload exceeds maximum byte budget.",
                        self.api
                    ),
                );
            }
            return None;
        }
        self.total_bytes = next;
        Some(())
    }

    fn read_charged_wtf16(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        s: Local<'_, v8::String>,
    ) -> Option<Arc<[u16]>> {
        self.charge_bytes(scope, s.length().saturating_mul(2))?;
        Some(read_wtf16(scope, s))
    }

    fn read_charged_str(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        s: Local<'_, v8::String>,
    ) -> Option<String> {
        self.charge_bytes(scope, s.length().saturating_mul(2))?;
        Some(s.to_rust_string_lossy(scope))
    }

    fn copy_u8_prop_bounded(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        obj: Local<'_, v8::Object>,
        key: &str,
    ) -> Option<Arc<[u8]>> {
        let Some(val) = get_prop(scope, obj, key) else {
            return Some(Arc::from([]));
        };
        if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
            self.charge_bytes(scope, view.byte_length())?;
            let mut out = vec![0u8; view.byte_length()];
            view.copy_contents(&mut out);
            return Some(out.into());
        }
        if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
            self.charge_bytes(scope, ab.byte_length())?;
            return Some(copy_ab_bytes(ab).into());
        }
        Some(Arc::from([]))
    }

    fn alloc_placeholder(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        placeholder: WireNode,
    ) -> Option<NodeId> {
        if self.nodes.len() >= MAX_WIRE_NODES {
            if self.mode != EncodeMode::Storage {
                throw_range_err(
                    scope,
                    &format!(
                        "Failed to execute '{}': Serialized object graph exceeds maximum node count.",
                        self.api
                    ),
                );
            }
            return None;
        }
        let id = self.nodes.len();
        self.nodes.push(placeholder);
        Some(id)
    }

    fn alloc_and_mark(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        seen: Local<'_, v8::Map>,
        val: Local<'_, v8::Value>,
        node: WireNode,
    ) -> Option<NodeId> {
        let id = self.alloc_placeholder(scope, node)?;
        let id_v = v8::Integer::new_from_unsigned(scope, id as u32);
        let _ = seen.set(scope, val, id_v.into());
        Some(id)
    }

    fn push_opaque(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        seen: Local<'_, v8::Map>,
        src_val: Local<'_, v8::Value>,
        cloned_val: Local<'s, v8::Value>,
    ) -> Option<NodeId> {
        let idx = self.opaque.len();
        self.opaque.push(cloned_val);
        self.alloc_and_mark(scope, seen, src_val, WireNode::InRealmOpaque(idx))
    }

    fn encode_ab(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        ab: Local<'s, v8::ArrayBuffer>,
        seen: Local<'_, v8::Map>,
    ) -> Option<NodeId> {
        let ab_v: Local<v8::Value> = ab.into();
        if seen.has(scope, ab_v).unwrap_or(false) {
            return seen
                .get(scope, ab_v)
                .and_then(|v| v.uint32_value(scope))
                .map(|u| u as usize);
        }
        if ab.was_detached() {
            if self.mode != EncodeMode::Storage {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute '{}': An ArrayBuffer is detached and could not be cloned.",
                        self.api
                    ),
                    "DataCloneError",
                );
            }
            return None;
        }
        self.charge_bytes(scope, ab.byte_length())?;
        if self.mode != EncodeMode::Storage && is_ab_resizable(scope, ab) {
            let ctx = scope.get_current_context();
            let ser = v8::ValueSerializer::new(scope, Box::new(ScSerializerDelegate));
            ser.write_header();
            ser.write_value(ctx, ab_v)?;
            let bytes: Arc<[u8]> = ser.release().into();
            return self.alloc_and_mark(scope, seen, ab_v, WireNode::ResizableArrayBuffer(bytes));
        }
        let bytes: Arc<[u8]> = copy_ab_bytes(ab).into();
        self.alloc_and_mark(scope, seen, ab_v, WireNode::ArrayBuffer(bytes))
    }

    fn detect_typed_array_kind(val: Local<'_, v8::Value>) -> Option<TypedArrayKind> {
        if val.is_int8_array() {
            Some(TypedArrayKind::Int8)
        } else if val.is_uint8_array() {
            Some(TypedArrayKind::Uint8)
        } else if val.is_uint8_clamped_array() {
            Some(TypedArrayKind::Uint8Clamped)
        } else if val.is_int16_array() {
            Some(TypedArrayKind::Int16)
        } else if val.is_uint16_array() {
            Some(TypedArrayKind::Uint16)
        } else if val.is_int32_array() {
            Some(TypedArrayKind::Int32)
        } else if val.is_uint32_array() {
            Some(TypedArrayKind::Uint32)
        } else if val.is_float16_array() {
            Some(TypedArrayKind::Float16)
        } else if val.is_float32_array() {
            Some(TypedArrayKind::Float32)
        } else if val.is_float64_array() {
            Some(TypedArrayKind::Float64)
        } else if val.is_big_int64_array() {
            Some(TypedArrayKind::BigInt64)
        } else if val.is_big_uint64_array() {
            Some(TypedArrayKind::BigUint64)
        } else {
            None
        }
    }

    #[inline(never)]
    fn try_encode_leaf(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        global: Local<'_, v8::Object>,
        val: Local<'s, v8::Value>,
        seen: Local<'_, v8::Map>,
        depth: usize,
    ) -> Result<Option<WireVal>, ()> {
        if val.is_undefined() {
            return Ok(Some(WireVal::Undefined));
        }
        if val.is_null() {
            return Ok(Some(WireVal::Null));
        }
        if val.is_boolean() {
            return Ok(Some(WireVal::Bool(val.boolean_value(scope))));
        }
        if val.is_number() {
            return Ok(Some(WireVal::Number(
                val.number_value(scope).unwrap_or(f64::NAN),
            )));
        }
        if let Ok(bi) = Local::<v8::BigInt>::try_from(val) {
            let wc = bi.word_count();
            self.charge_bytes(scope, wc.saturating_mul(8)).ok_or(())?;
            let mut words = vec![0u64; wc];
            let (sign_bit, _) = bi.to_words_array(&mut words);
            return Ok(Some(WireVal::BigInt { sign_bit, words }));
        }
        if let Ok(s) = Local::<v8::String>::try_from(val) {
            self.charge_bytes(scope, s.length().saturating_mul(2))
                .ok_or(())?;
            return Ok(Some(WireVal::Str(read_wtf16(scope, s))));
        }
        if val.is_function()
            || val.is_symbol()
            || val.is_proxy()
            || val.is_promise()
            || val.is_weak_map()
            || val.is_weak_set()
            || !val.is_object()
        {
            if self.mode == EncodeMode::Storage {
                return Ok(Some(WireVal::Undefined));
            }
            throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute '{}': value could not be cloned.",
                    self.api
                ),
                "DataCloneError",
            );
            return Err(());
        }
        if seen.has(scope, val).unwrap_or(false) {
            let id = seen
                .get(scope, val)
                .and_then(|v| v.uint32_value(scope))
                .ok_or(())? as usize;
            return Ok(Some(WireVal::Node(id)));
        }
        let obj = Local::<v8::Object>::try_from(val).map_err(|_| ())?;

        // SharedArrayBuffer
        if let Ok(sab) = Local::<v8::SharedArrayBuffer>::try_from(val) {
            match self.mode {
                EncodeMode::Storage => {
                    let len = sab.byte_length();
                    self.charge_bytes(scope, len).ok_or(())?;
                    let bs_store = sab.get_backing_store();
                    let mut bytes = Vec::with_capacity(len);
                    for i in 0..len {
                        bytes.push(bs_store[i].get());
                    }
                    let id = self
                        .alloc_and_mark(scope, seen, val, WireNode::ArrayBuffer(bytes.into()))
                        .ok_or(())?;
                    return Ok(Some(WireVal::Node(id)));
                }
                EncodeMode::InRealm => {
                    if !prop_bool(scope, global, "crossOriginIsolated") {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'structuredClone': SharedArrayBuffer cannot be cloned without cross-origin isolation.",
                            "DataCloneError",
                        );
                        return Err(());
                    }
                    let id = self.push_opaque(scope, seen, val, val).ok_or(())?;
                    return Ok(Some(WireVal::Node(id)));
                }
                EncodeMode::CrossIsolate => {
                    let node =
                        super::extra::encode_cross_isolate_sab(scope, global, sab, self.api)?;
                    let id = self.alloc_and_mark(scope, seen, val, node).ok_or(())?;
                    return Ok(Some(WireVal::Node(id)));
                }
            }
        }

        // ArrayBufferView (DataView / TypedArray)
        if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
            let is_sab_backed =
                get_prop(scope, obj, "buffer").is_some_and(|b| b.is_shared_array_buffer());
            if !is_sab_backed && let Some(ab) = view.buffer(scope) {
                let resizable = self.mode != EncodeMode::Storage && is_ab_resizable(scope, ab);
                if resizable {
                    if ab.was_detached() {
                        throw_dom_exception(
                            scope,
                            &format!(
                                "Failed to execute '{}': An ArrayBuffer is detached and could not be cloned.",
                                self.api
                            ),
                            "DataCloneError",
                        );
                        return Err(());
                    }
                    let ctx = scope.get_current_context();
                    let ser = v8::ValueSerializer::new(scope, Box::new(ScSerializerDelegate));
                    ser.write_header();
                    ser.transfer_array_buffer(0, ab);
                    ser.write_value(ctx, val).ok_or(())?;
                    let v8_bytes: Arc<[u8]> = ser.release().into();
                    let buf_node = self.encode_ab(scope, ab, seen).ok_or(())?;
                    let id = self
                        .alloc_and_mark(
                            scope,
                            seen,
                            val,
                            WireNode::ResizableView { buf_node, v8_bytes },
                        )
                        .ok_or(())?;
                    return Ok(Some(WireVal::Node(id)));
                }
                let off = view.byte_offset();
                let blen = view.byte_length();
                let buf_node = self.encode_ab(scope, ab, seen).ok_or(())?;
                let node = if val.is_data_view() {
                    WireNode::DataView {
                        buf_node,
                        byte_offset: off,
                        byte_len: blen,
                    }
                } else {
                    let kind = Self::detect_typed_array_kind(val).unwrap_or(TypedArrayKind::Uint8);
                    let bpe = kind.bytes_per_element();
                    WireNode::TypedArray {
                        kind,
                        buf_node,
                        byte_offset: off,
                        elem_len: blen / bpe,
                    }
                };
                let id = self.alloc_and_mark(scope, seen, val, node).ok_or(())?;
                return Ok(Some(WireVal::Node(id)));
            }

            // SharedArrayBuffer-backed view
            if self.mode == EncodeMode::InRealm {
                if let Some(sab) = get_prop(scope, obj, "buffer")
                    .and_then(|v| Local::<v8::SharedArrayBuffer>::try_from(v).ok())
                {
                    if !prop_bool(scope, global, "crossOriginIsolated") {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'structuredClone': SharedArrayBuffer transfer requires cross-origin isolation.",
                            "DataCloneError",
                        );
                        return Err(());
                    }
                    let ctx = scope.get_current_context();
                    let ser = v8::ValueSerializer::new(scope, Box::new(ScSabSerializerDelegate));
                    ser.write_header();
                    ser.write_value(ctx, val).ok_or(())?;
                    let bytes = ser.release();
                    let deser =
                        v8::ValueDeserializer::new(scope, Box::new(ScDeserializerDelegate), &bytes);
                    deser.read_header(ctx).ok_or(())?;
                    deser.transfer_shared_array_buffer(0, sab);
                    let copy = deser.read_value(ctx).ok_or(())?;
                    let id = self.push_opaque(scope, seen, val, copy).ok_or(())?;
                    return Ok(Some(WireVal::Node(id)));
                }
            } else if self.mode == EncodeMode::CrossIsolate {
                if let Some((sab, is_dv, kind, off, blen)) =
                    super::extra::extract_cross_isolate_sab_view(
                        scope, global, val, obj, view, self.api,
                    )?
                {
                    let sab_val: Local<v8::Value> = sab.into();
                    let buf_node = if seen.has(scope, sab_val).unwrap_or(false) {
                        seen.get(scope, sab_val)
                            .and_then(|v| v.uint32_value(scope))
                            .ok_or(())? as usize
                    } else {
                        let sab_node = WireNode::SharedArrayBuffer(sab.get_backing_store());
                        self.alloc_and_mark(scope, seen, sab_val, sab_node)
                            .ok_or(())?
                    };
                    let node = super::extra::make_view_wire_node(is_dv, kind, buf_node, off, blen);
                    let id = self.alloc_and_mark(scope, seen, val, node).ok_or(())?;
                    return Ok(Some(WireVal::Node(id)));
                }
            } else if self.mode == EncodeMode::Storage {
                let blen = view.byte_length();
                self.charge_bytes(scope, blen).ok_or(())?;
                let mut bytes = vec![0u8; blen];
                view.copy_contents(&mut bytes);
                let buf_node = self
                    .alloc_placeholder(scope, WireNode::ArrayBuffer(bytes.into()))
                    .ok_or(())?;
                let node = if val.is_data_view() {
                    WireNode::DataView {
                        buf_node,
                        byte_offset: 0,
                        byte_len: blen,
                    }
                } else {
                    let kind = Self::detect_typed_array_kind(val).unwrap_or(TypedArrayKind::Uint8);
                    let bpe = kind.bytes_per_element();
                    WireNode::TypedArray {
                        kind,
                        buf_node,
                        byte_offset: 0,
                        elem_len: blen / bpe,
                    }
                };
                let id = self.alloc_and_mark(scope, seen, val, node).ok_or(())?;
                return Ok(Some(WireVal::Node(id)));
            }
            throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute '{}': ArrayBufferView buffer unavailable.",
                    self.api
                ),
                "DataCloneError",
            );
            return Err(());
        }

        // ArrayBuffer
        if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
            let id = self.encode_ab(scope, ab, seen).ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // OPFS FileSystemHandle (verified via unforgeable v8::Private slots)
        if let Some((origin, path, kind)) = opfs::read_opfs_handle_meta(scope, obj) {
            self.has_opfs_handle = true;
            let id = self
                .alloc_and_mark(
                    scope,
                    seen,
                    val,
                    WireNode::OpfsHandle { origin, path, kind },
                )
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // FileList
        if get_ctor_obj(scope, global, "FileList")
            .is_some_and(|flc| is_instance_of_ctor(scope, val, flc))
        {
            let id = self.alloc_empty_node(scope, seen, val).ok_or(())?;
            let len = prop_u32(scope, obj, "length").unwrap_or(0);
            let mut items = Vec::with_capacity((len as usize).min(4096));
            for i in 0..len {
                if let Some(item) = obj.get_index(scope, i) {
                    let enc_item = self
                        .encode_val(scope, global, item, seen, depth + 1)
                        .ok_or(())?;
                    items.push(enc_item);
                }
            }
            self.set_node(id, WireNode::FileList { items });
            return Ok(Some(WireVal::Node(id)));
        }

        // File (must run before Blob)
        if get_ctor(scope, global, "File")
            .is_some_and(|fc| is_instance_of_ctor(scope, val, fc.into()))
        {
            let bytes = self.copy_u8_prop_bounded(scope, obj, "_bytes").ok_or(())?;
            let mime = match get_prop(scope, obj, "type")
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
            {
                Some(s) => self.read_charged_str(scope, s).ok_or(())?,
                None => String::new(),
            };
            let name = match get_prop(scope, obj, "name")
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
            {
                Some(s) => self.read_charged_wtf16(scope, s).ok_or(())?,
                None => Arc::from([]),
            };
            let last_modified = get_prop(scope, obj, "lastModified")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let id = self
                .alloc_and_mark(
                    scope,
                    seen,
                    val,
                    WireNode::File {
                        bytes,
                        mime,
                        name,
                        last_modified,
                    },
                )
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // Blob
        if get_ctor(scope, global, "Blob")
            .is_some_and(|bc| is_instance_of_ctor(scope, val, bc.into()))
        {
            let bytes = self.copy_u8_prop_bounded(scope, obj, "_bytes").ok_or(())?;
            let mime = match get_prop(scope, obj, "type")
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
            {
                Some(s) => self.read_charged_str(scope, s).ok_or(())?,
                None => String::new(),
            };
            let id = self
                .alloc_and_mark(scope, seen, val, WireNode::Blob { bytes, mime })
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // ImageBitmap (serializable & transferable)
        if get_ctor_obj(scope, global, "ImageBitmap")
            .is_some_and(|ibc| is_instance_of_ctor(scope, val, ibc))
        {
            if crate::webidl::core::v8_util::get_priv_bool(scope, obj, PRIV_IB_DETACHED) {
                if self.mode == EncodeMode::Storage {
                    return Ok(Some(WireVal::Undefined));
                }
                throw_dom_exception(
                    scope,
                    &format!("Failed to execute '{}': ImageBitmap is detached.", self.api),
                    "DataCloneError",
                );
                return Err(());
            }
            let width = prop_f64(scope, obj, "width").unwrap_or(0.0);
            let height = prop_f64(scope, obj, "height").unwrap_or(0.0);
            let rgba = super::extra::read_image_bitmap_rgba(scope, obj);
            let id = self
                .alloc_and_mark(
                    scope,
                    seen,
                    val,
                    WireNode::ImageBitmap {
                        width,
                        height,
                        rgba,
                    },
                )
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // Date
        if let Ok(dt) = Local::<v8::Date>::try_from(val) {
            let id = self
                .alloc_and_mark(scope, seen, val, WireNode::Date(dt.value_of()))
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // RegExp
        if val.is_reg_exp() {
            let source = match get_prop(scope, obj, "source")
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
            {
                Some(s) => self.read_charged_wtf16(scope, s).ok_or(())?,
                None => Arc::from([]),
            };
            let flags = match get_prop(scope, obj, "flags")
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
            {
                Some(s) => self.read_charged_str(scope, s).ok_or(())?,
                None => String::new(),
            };
            let id = self
                .alloc_and_mark(scope, seen, val, WireNode::RegExp { source, flags })
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // ImageData
        if get_ctor(scope, global, "ImageData")
            .is_some_and(|ic| is_instance_of_ctor(scope, val, ic.into()))
        {
            let width = get_prop(scope, obj, "width")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(1);
            let height = get_prop(scope, obj, "height")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(1);
            let data = self.copy_u8_prop_bounded(scope, obj, "data").ok_or(())?;
            let id = self
                .alloc_and_mark(
                    scope,
                    seen,
                    val,
                    WireNode::ImageData {
                        width,
                        height,
                        data,
                    },
                )
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // DOMRect / DOMRectReadOnly (check mutable subclass before ReadOnly parent)
        let is_rect = get_ctor_obj(scope, global, "DOMRect")
            .is_some_and(|rc| is_instance_of_ctor(scope, val, rc));
        let is_rect_ro = !is_rect
            && get_ctor_obj(scope, global, "DOMRectReadOnly")
                .is_some_and(|rc| is_instance_of_ctor(scope, val, rc));
        if is_rect || is_rect_ro {
            let x = prop_f64(scope, obj, "x").unwrap_or(0.0);
            let y = prop_f64(scope, obj, "y").unwrap_or(0.0);
            let width = prop_f64(scope, obj, "width").unwrap_or(0.0);
            let height = prop_f64(scope, obj, "height").unwrap_or(0.0);
            let id = self
                .alloc_and_mark(
                    scope,
                    seen,
                    val,
                    WireNode::DomRect {
                        readonly: is_rect_ro,
                        x,
                        y,
                        width,
                        height,
                    },
                )
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // DOMPoint / DOMPointReadOnly (check mutable subclass before ReadOnly parent)
        let is_point = get_ctor_obj(scope, global, "DOMPoint")
            .is_some_and(|pc| is_instance_of_ctor(scope, val, pc));
        let is_point_ro = !is_point
            && get_ctor_obj(scope, global, "DOMPointReadOnly")
                .is_some_and(|pc| is_instance_of_ctor(scope, val, pc));
        if is_point || is_point_ro {
            let x = prop_f64(scope, obj, "x").unwrap_or(0.0);
            let y = prop_f64(scope, obj, "y").unwrap_or(0.0);
            let z = prop_f64(scope, obj, "z").unwrap_or(0.0);
            let w = prop_f64(scope, obj, "w").unwrap_or(1.0);
            let id = self
                .alloc_and_mark(
                    scope,
                    seen,
                    val,
                    WireNode::DomPoint {
                        readonly: is_point_ro,
                        x,
                        y,
                        z,
                        w,
                    },
                )
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // DOMMatrix / DOMMatrixReadOnly (check mutable subclass before ReadOnly parent)
        let is_mat = get_ctor_obj(scope, global, "DOMMatrix")
            .is_some_and(|mc| is_instance_of_ctor(scope, val, mc));
        let is_mat_ro = !is_mat
            && get_ctor_obj(scope, global, "DOMMatrixReadOnly")
                .is_some_and(|mc| is_instance_of_ctor(scope, val, mc));
        if is_mat || is_mat_ro {
            let is_2d = get_prop(scope, obj, "is2D").is_some_and(|v| v.boolean_value(scope));
            let mut values = [0.0f64; 16];
            for (idx, k) in [
                "m11", "m12", "m13", "m14", "m21", "m22", "m23", "m24", "m31", "m32", "m33", "m34",
                "m41", "m42", "m43", "m44",
            ]
            .iter()
            .enumerate()
            {
                values[idx] = prop_f64(scope, obj, k).unwrap_or(0.0);
            }
            let id = self
                .alloc_and_mark(
                    scope,
                    seen,
                    val,
                    WireNode::DomMatrix {
                        readonly: is_mat_ro,
                        is_2d,
                        values,
                    },
                )
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // ToolExecutionError (must run before DOMException since it subclasses DOMException)
        if let Some(cause_val) = crate::webidl::dom::webmcp_api::read_tee_cause(scope, obj) {
            let message = match get_prop(scope, obj, "message").and_then(|v| v.to_string(scope)) {
                Some(s) => self.read_charged_wtf16(scope, s).ok_or(())?,
                None => Arc::from([]),
            };
            let id = self
                .alloc_and_mark(
                    scope,
                    seen,
                    val,
                    WireNode::ToolExecutionError {
                        message: message.clone(),
                        cause: WireVal::Undefined,
                    },
                )
                .ok_or(())?;
            let cause = self
                .encode_val(scope, global, cause_val, seen, depth + 1)
                .ok_or(())?;
            self.set_node(id, WireNode::ToolExecutionError { message, cause });
            return Ok(Some(WireVal::Node(id)));
        }

        // DOMException (must run before generic Error / EventTarget checks)
        if get_ctor_obj(scope, global, "DOMException")
            .is_some_and(|dc| is_instance_of_ctor(scope, val, dc))
        {
            let name = match get_prop(scope, obj, "name")
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
            {
                Some(s) => self.read_charged_str(scope, s).ok_or(())?,
                None => "Error".to_string(),
            };
            let message = match get_prop(scope, obj, "message").and_then(|v| v.to_string(scope)) {
                Some(s) => self.read_charged_wtf16(scope, s).ok_or(())?,
                None => Arc::from([]),
            };
            let id = self
                .alloc_and_mark(scope, seen, val, WireNode::DomException { name, message })
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // Reject Window, DOM Node, un-transferred MessagePort / OffscreenCanvas /
        // ReadableStream, and non-serializable WebIDL platform objects.
        if self.mode != EncodeMode::Storage
            && (obj.strict_equals(global.into())
                || prop_bool(scope, obj, "_isIframeWin")
                || get_ctor_obj(scope, global, "Node")
                    .is_some_and(|nc| is_instance_of_ctor(scope, val, nc))
                || get_ctor_obj(scope, global, "MessagePort")
                    .is_some_and(|mc| is_instance_of_ctor(scope, val, mc))
                || get_ctor_obj(scope, global, "OffscreenCanvas")
                    .is_some_and(|oc| is_instance_of_ctor(scope, val, oc))
                || rs_rec_priv(scope, obj).is_some()
                || ws_stream_rec(scope, obj).is_some()
                || ts_pair_of(scope, obj).is_some()
                || worker_net::is_uncloneable_platform_obj(scope, global, obj, val))
        {
            throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute '{}': object could not be cloned.",
                    self.api
                ),
                "DataCloneError",
            );
            return Err(());
        }

        // CrossIsolate WebAssembly.Module & CryptoKey
        if self.mode == EncodeMode::CrossIsolate
            && let Some(extra_node) =
                super::extra::try_encode_wasm_or_cryptokey(scope, global, val, obj)
        {
            let id = self
                .alloc_and_mark(scope, seen, val, extra_node)
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // In-realm WebAssembly.Module (cloneable within the same agent cluster)
        if self.mode == EncodeMode::InRealm && val.is_wasm_module_object() {
            self.has_wasm_module = true;
            let id = self.push_opaque(scope, seen, val, val).ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // In-realm custom clone hooks (e.g. CryptoKey)
        if self.mode == EncodeMode::InRealm {
            let sym_tag = v8::Symbol::get_to_string_tag(scope);
            if let Some(tag_v) = obj.get(scope, sym_tag.into()).filter(|v| v.is_string())
                && let Some(hooks) = priv_get_obj(scope, global, b"diting#g:clone_hooks")
                && let Some(hook) = hooks.get(scope, tag_v).and_then(as_fn)
            {
                let tmp_seen = v8::Map::new(scope);
                let cloned_v = hook
                    .call(scope, hooks.into(), &[val, tmp_seen.into()])
                    .ok_or(())?;
                let id = self.push_opaque(scope, seen, val, cloned_v).ok_or(())?;
                return Ok(Some(WireVal::Node(id)));
            }
        }

        // Boxed primitives
        if val.is_boolean_object() {
            let b = call_method(scope, obj, "valueOf", &[])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            let id = self
                .alloc_and_mark(scope, seen, val, WireNode::BoxedBool(b))
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }
        if val.is_number_object() {
            let n = call_method(scope, obj, "valueOf", &[])
                .and_then(|v| v.number_value(scope))
                .unwrap_or(f64::NAN);
            let id = self
                .alloc_and_mark(scope, seen, val, WireNode::BoxedNumber(n))
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }
        if val.is_string_object() {
            let s = match call_method(scope, obj, "valueOf", &[]).and_then(|v| v.to_string(scope)) {
                Some(sv) => self.read_charged_wtf16(scope, sv).ok_or(())?,
                None => Arc::from([]),
            };
            let id = self
                .alloc_and_mark(scope, seen, val, WireNode::BoxedString(s))
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }
        if val.is_big_int_object() {
            let (sign_bit, words) = match call_method(scope, obj, "valueOf", &[])
                .and_then(|v| Local::<v8::BigInt>::try_from(v).ok())
            {
                Some(bi) => {
                    let wc = bi.word_count();
                    self.charge_bytes(scope, wc.saturating_mul(8)).ok_or(())?;
                    let mut w = vec![0u64; wc];
                    let (sb, _) = bi.to_words_array(&mut w);
                    (sb, w)
                }
                None => (false, Vec::new()),
            };
            let id = self
                .alloc_and_mark(scope, seen, val, WireNode::BoxedBigInt { sign_bit, words })
                .ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }
        Ok(None)
    }

    #[inline(never)]
    fn encode_error(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        global: Local<'_, v8::Object>,
        val: Local<'s, v8::Value>,
        obj: Local<'s, v8::Object>,
        seen: Local<'_, v8::Map>,
        depth: usize,
    ) -> Option<WireVal> {
        let nm_str = get_prop(scope, obj, "name")
            .filter(|v| !v.is_undefined())
            .and_then(|v| {
                v8::tc_scope!(let tc, scope);
                v.to_string(tc)
                    .filter(|s| s.length() <= 32)
                    .map(|s| s.to_rust_string_lossy(tc))
            })
            .unwrap_or_else(|| "Error".to_string());
        let ctor = match nm_str.as_str() {
            "EvalError" | "RangeError" | "ReferenceError" | "SyntaxError" | "TypeError"
            | "URIError" => nm_str,
            _ => "Error".to_string(),
        };
        let id = self.alloc_and_mark(
            scope,
            seen,
            val,
            WireNode::Error {
                ctor: ctor.clone(),
                has_message: false,
                message: Arc::from([]),
                stack: None,
                cause: None,
            },
        )?;
        // HTML §2.7.3 step 14: only serialize an own data property `message`
        // (ignoring inherited messages and accessor getters), stringifying non-string values.
        let mk = v8_str(scope, "message");
        let desc_opt = get_ctor_obj(scope, global, "Object")
            .and_then(|oc| {
                call_method(
                    scope,
                    oc,
                    "getOwnPropertyDescriptor",
                    &[obj.into(), mk.into()],
                )
            })
            .and_then(as_obj);
        let (has_message, message) = if let Some(desc) = desc_opt {
            let vk = v8_str(scope, "value");
            if desc.has_own_property(scope, vk.into()).unwrap_or(false) {
                let mv = desc
                    .get(scope, vk.into())
                    .unwrap_or_else(|| v8::undefined(scope).into());
                if mv.is_symbol() {
                    (false, Arc::from([]))
                } else {
                    let s = mv.to_string(scope)?;
                    (true, self.read_charged_wtf16(scope, s)?)
                }
            } else {
                (false, Arc::from([]))
            }
        } else {
            (false, Arc::from([]))
        };
        let stack = match get_prop(scope, obj, "stack")
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
        {
            Some(s) => Some(self.read_charged_wtf16(scope, s)?),
            None => None,
        };
        let ck = v8_str(scope, "cause");
        let cause = if obj.has_own_property(scope, ck.into()).unwrap_or(false) {
            let cv = obj.get(scope, ck.into())?;
            Some(self.encode_val(scope, global, cv, seen, depth + 1)?)
        } else {
            None
        };
        self.nodes[id] = WireNode::Error {
            ctor,
            has_message,
            message,
            stack,
            cause,
        };
        Some(WireVal::Node(id))
    }

    #[inline(never)]
    fn alloc_empty_node(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        seen: Local<'_, v8::Map>,
        val: Local<'_, v8::Value>,
    ) -> Option<NodeId> {
        self.alloc_and_mark(scope, seen, val, WireNode::BoxedBool(false))
    }

    #[inline(never)]
    fn set_node(&mut self, id: NodeId, node: WireNode) {
        self.nodes[id] = node;
    }

    fn encode_val(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        global: Local<'_, v8::Object>,
        val: Local<'s, v8::Value>,
        seen: Local<'_, v8::Map>,
        depth: usize,
    ) -> Option<WireVal> {
        if depth >= self.max_depth {
            if self.mode == EncodeMode::Storage {
                return Some(WireVal::Undefined);
            }
            throw_range_err(scope, "Maximum call stack size exceeded");
            return None;
        }
        match self.try_encode_leaf(scope, global, val, seen, depth) {
            Ok(Some(v)) => return Some(v),
            Err(()) => return None,
            Ok(None) => {}
        }
        let obj = Local::<v8::Object>::try_from(val).ok()?;

        // Map
        if let Ok(src_map) = Local::<v8::Map>::try_from(val) {
            let id = self.alloc_empty_node(scope, seen, val)?;
            let pairs = src_map.as_array(scope);
            let len = pairs.length();
            self.charge_bytes(scope, (len as usize).saturating_mul(16))?;
            let mut entries = Vec::with_capacity(((len / 2) as usize).min(4096));
            let mut i = 0;
            while i + 1 < len {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    return None;
                }
                let k = pairs.get_index(scope, i)?;
                let v = pairs.get_index(scope, i + 1)?;
                let ck = self.encode_val(scope, global, k, seen, depth + 1)?;
                let cv = self.encode_val(scope, global, v, seen, depth + 1)?;
                entries.push((ck, cv));
                i += 2;
            }
            self.set_node(id, WireNode::Map { entries });
            return Some(WireVal::Node(id));
        }

        // Set
        if let Ok(src_set) = Local::<v8::Set>::try_from(val) {
            let id = self.alloc_empty_node(scope, seen, val)?;
            let arr = src_set.as_array(scope);
            self.charge_bytes(scope, (arr.length() as usize).saturating_mul(16))?;
            let mut items = Vec::with_capacity((arr.length() as usize).min(4096));
            for i in 0..arr.length() {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    return None;
                }
                let v = arr.get_index(scope, i)?;
                items.push(self.encode_val(scope, global, v, seen, depth + 1)?);
            }
            self.set_node(id, WireNode::Set { items });
            return Some(WireVal::Node(id));
        }

        // Error
        let is_err = val.is_native_error()
            || get_ctor_obj(scope, global, "Error")
                .is_some_and(|ec| is_instance_of_ctor(scope, val, ec));
        if is_err {
            return self.encode_error(scope, global, val, obj, seen, depth);
        }

        let args = v8::GetPropertyNamesArgsBuilder::new()
            .mode(v8::KeyCollectionMode::OwnOnly)
            .property_filter(v8::PropertyFilter::ONLY_ENUMERABLE)
            .build();
        let id = self.alloc_empty_node(scope, seen, val)?;

        // Array (preserves length, sparse holes, and expando own enumerable properties)
        if let Ok(arr) = Local::<v8::Array>::try_from(val) {
            let len = arr.length();
            let mut entries = Vec::new();
            if let Some(keys) = obj.get_own_property_names(scope, args) {
                self.charge_bytes(scope, (keys.length() as usize).saturating_mul(24))?;
                for i in 0..keys.length() {
                    if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                        return None;
                    }
                    let Some(kv) = keys.get_index(scope, i).filter(|k| !k.is_symbol()) else {
                        continue;
                    };
                    let ek = if kv.is_uint32() {
                        WireVal::Number(kv.uint32_value(scope).unwrap_or(0) as f64)
                    } else if let Some(ks) = kv.to_string(scope) {
                        WireVal::Str(self.read_charged_wtf16(scope, ks)?)
                    } else {
                        continue;
                    };
                    let ev = obj.get(scope, kv)?;
                    let cev = self.encode_val(scope, global, ev, seen, depth + 1)?;
                    entries.push((ek, cev));
                }
            }
            self.set_node(id, WireNode::Array { len, entries });
            return Some(WireVal::Node(id));
        }

        // Plain Object
        let mut props = Vec::new();
        if let Some(keys) = obj.get_own_property_names(scope, args) {
            self.charge_bytes(scope, (keys.length() as usize).saturating_mul(24))?;
            for i in 0..keys.length() {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    return None;
                }
                let Some(kv) = keys.get_index(scope, i).filter(|k| !k.is_symbol()) else {
                    continue;
                };
                let Some(ks) = kv.to_string(scope) else {
                    continue;
                };
                let key_units = self.read_charged_wtf16(scope, ks)?;
                let pv = obj.get(scope, kv)?;
                let cpv = self.encode_val(scope, global, pv, seen, depth + 1)?;
                props.push((key_units, cpv));
            }
        }
        self.set_node(id, WireNode::Object { props });
        Some(WireVal::Node(id))
    }
}

pub(super) fn serialize_wire_value_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
    forbid_ports: &[Local<'_, v8::Object>],
) -> Option<WirePayload> {
    let tx = parse_transfer_list(
        scope,
        global,
        transfer_or_opts,
        allow_seq,
        true,
        forbid_ports,
        "postMessage",
    )?;
    let seen = v8::Map::new(scope);
    let mut enc = WireEncoder::new(EncodeMode::CrossIsolate, "postMessage");

    for (port_idx, port_obj) in tx.ports.iter().enumerate() {
        let node_id = enc.alloc_placeholder(scope, WireNode::TransferredPort(port_idx))?;
        let id_v = v8::Integer::new_from_unsigned(scope, node_id as u32);
        let pv: Local<v8::Value> = (*port_obj).into();
        let _ = seen.set(scope, pv, id_v.into());
    }
    let mut next_sp_idx = 0usize;
    for rs_obj in &tx.readable_streams {
        let node_id =
            enc.alloc_placeholder(scope, WireNode::TransferredReadableStream(next_sp_idx))?;
        next_sp_idx += 1;
        let id_v = v8::Integer::new_from_unsigned(scope, node_id as u32);
        let rv: Local<v8::Value> = (*rs_obj).into();
        let _ = seen.set(scope, rv, id_v.into());
    }
    for ws_obj in &tx.writable_streams {
        let node_id =
            enc.alloc_placeholder(scope, WireNode::TransferredWritableStream(next_sp_idx))?;
        next_sp_idx += 1;
        let id_v = v8::Integer::new_from_unsigned(scope, node_id as u32);
        let wv: Local<v8::Value> = (*ws_obj).into();
        let _ = seen.set(scope, wv, id_v.into());
    }
    for ts_obj in &tx.transform_streams {
        let r_idx = next_sp_idx;
        let w_idx = next_sp_idx + 1;
        next_sp_idx += 2;
        let node_id =
            enc.alloc_placeholder(scope, WireNode::TransferredTransformStream(r_idx, w_idx))?;
        let id_v = v8::Integer::new_from_unsigned(scope, node_id as u32);
        let tv: Local<v8::Value> = (*ts_obj).into();
        let _ = seen.set(scope, tv, id_v.into());
    }
    for ib in &tx.image_bitmaps {
        let width = prop_f64(scope, *ib, "width").unwrap_or(0.0);
        let height = prop_f64(scope, *ib, "height").unwrap_or(0.0);
        let rgba = read_image_bitmap_rgba(scope, *ib);
        enc.alloc_and_mark(
            scope,
            seen,
            (*ib).into(),
            WireNode::ImageBitmap {
                width,
                height,
                rgba,
            },
        )?;
    }
    for oc in &tx.offscreen_canvases {
        let width = prop_f64(scope, *oc, "width").unwrap_or(0.0);
        let height = prop_f64(scope, *oc, "height").unwrap_or(0.0);
        enc.alloc_and_mark(
            scope,
            seen,
            (*oc).into(),
            WireNode::OffscreenCanvas { width, height },
        )?;
    }

    let root = enc.encode_val(scope, global, value, seen, 0)?;

    for ab in &tx.abs {
        if ab.was_detached() {
            throw_dom_exception(
                scope,
                "Failed to execute 'postMessage': ArrayBuffer in transfer list was detached during serialization.",
                "DataCloneError",
            );
            return None;
        }
    }

    let stream_ports = super::stream_transfer::bridge_streams_for_cross_thread_transfer(
        scope,
        global,
        &tx.readable_streams,
        &tx.writable_streams,
        &tx.transform_streams,
    )?;
    let bridged_ports =
        message_port::bridge_ports_for_cross_thread_transfer(scope, global, &tx.ports)?;

    for ab in tx.abs {
        let _ = ab.detach(None);
    }
    for ib in tx.image_bitmaps {
        neuter_image_bitmap(scope, global, ib);
    }
    for oc in tx.offscreen_canvases {
        neuter_offscreen_canvas(scope, oc);
    }

    Some(WirePayload {
        nodes: enc.nodes,
        root,
        ports: bridged_ports,
        stream_ports,
    })
}

pub(super) fn clone_in_realm_with_options_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
    target_win: Option<Local<'_, v8::Object>>,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Array>, bool)> {
    let tx = parse_transfer_list(
        scope,
        global,
        transfer_or_opts,
        allow_seq,
        true,
        &[],
        "structuredClone",
    )?;
    let seen = v8::Map::new(scope);
    let mut enc = WireEncoder::new(EncodeMode::InRealm, "structuredClone");

    let mut port_pairs: Vec<(Local<'s, v8::Object>, Local<'s, v8::Object>)> =
        Vec::with_capacity(tx.ports.len());
    for port in &tx.ports {
        let new_port = message_port::mint_transferred_port(scope, global, *port)?;
        if let Some(tw) = target_win {
            message_port::stamp_port_owner_win(scope, global, new_port, tw);
        }
        enc.push_opaque(scope, seen, (*port).into(), new_port.into())?;
        port_pairs.push((*port, new_port));
    }
    for ib in &tx.image_bitmaps {
        let width = prop_f64(scope, *ib, "width").unwrap_or(0.0);
        let height = prop_f64(scope, *ib, "height").unwrap_or(0.0);
        let rgba = read_image_bitmap_rgba(scope, *ib);
        enc.alloc_and_mark(
            scope,
            seen,
            (*ib).into(),
            WireNode::ImageBitmap {
                width,
                height,
                rgba,
            },
        )?;
    }
    for oc in &tx.offscreen_canvases {
        let width = prop_f64(scope, *oc, "width").unwrap_or(0.0);
        let height = prop_f64(scope, *oc, "height").unwrap_or(0.0);
        enc.alloc_and_mark(
            scope,
            seen,
            (*oc).into(),
            WireNode::OffscreenCanvas { width, height },
        )?;
    }
    // Reserve opaque placeholder slots for streams BEFORE `encode_val`,
    // deferring actual stream lock/transfer until serialization AND detached
    // ArrayBuffer checks succeed so a `DataCloneError` never locks transferred streams.
    let mut rs_slots: Vec<(usize, Local<'s, v8::Object>)> =
        Vec::with_capacity(tx.readable_streams.len());
    for rs in &tx.readable_streams {
        let slot_idx = enc.opaque.len();
        enc.push_opaque(scope, seen, (*rs).into(), (*rs).into())?;
        rs_slots.push((slot_idx, *rs));
    }
    let mut ws_slots: Vec<(usize, Local<'s, v8::Object>)> =
        Vec::with_capacity(tx.writable_streams.len());
    for ws in &tx.writable_streams {
        let slot_idx = enc.opaque.len();
        enc.push_opaque(scope, seen, (*ws).into(), (*ws).into())?;
        ws_slots.push((slot_idx, *ws));
    }
    let mut ts_slots: Vec<(usize, Local<'s, v8::Object>)> =
        Vec::with_capacity(tx.transform_streams.len());
    for ts in &tx.transform_streams {
        let slot_idx = enc.opaque.len();
        enc.push_opaque(scope, seen, (*ts).into(), (*ts).into())?;
        ts_slots.push((slot_idx, *ts));
    }

    let root = enc.encode_val(scope, global, value, seen, 0)?;

    for ab in &tx.abs {
        if ab.was_detached() {
            throw_dom_exception(
                scope,
                "Failed to execute 'structuredClone': ArrayBuffer in transfer list was detached during serialization.",
                "DataCloneError",
            );
            return None;
        }
    }

    for (slot_idx, rs) in rs_slots {
        let new_rs = super::stream_transfer::transfer_readable_stream_in_realm(
            scope, global, target_win, rs,
        )?;
        enc.opaque[slot_idx] = new_rs.into();
    }
    for (slot_idx, ws) in ws_slots {
        let new_ws = super::stream_transfer::transfer_writable_stream_in_realm(
            scope, global, target_win, ws,
        )?;
        enc.opaque[slot_idx] = new_ws.into();
    }
    for (slot_idx, ts) in ts_slots {
        let new_ts = super::stream_transfer::transfer_transform_stream_in_realm(
            scope, global, target_win, ts,
        )?;
        enc.opaque[slot_idx] = new_ts.into();
    }

    let has_wasm = enc.has_wasm_module;
    let decode_global = super::stream_transfer::target_global_for_win(scope, global, target_win);
    let payload = WirePayload {
        nodes: enc.nodes,
        root,
        ports: Vec::new(),
        stream_ports: Vec::new(),
    };
    let cloned = decode_payload(
        scope,
        decode_global,
        &payload,
        &[],
        &[],
        &enc.opaque,
        MAX_IN_REALM_DEPTH,
    )?;

    for ab in tx.abs {
        let _ = ab.detach(None);
    }
    for ib in tx.image_bitmaps {
        neuter_image_bitmap(scope, global, ib);
    }
    for oc in tx.offscreen_canvases {
        neuter_offscreen_canvas(scope, oc);
    }
    message_port::commit_port_transfers(scope, global, &port_pairs);
    let ports_arr = v8::Array::new(scope, port_pairs.len() as i32);
    for (idx, (_, new_port)) in port_pairs.iter().enumerate() {
        ports_arr.set_index(scope, idx as u32, (*new_port).into());
    }
    Some((cloned, ports_arr, has_wasm))
}

pub(super) fn clone_between_realms_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    target_ctx: Option<Local<'s, v8::Context>>,
    value: Local<'s, v8::Value>,
    same_origin: bool,
    same_site: bool,
    strip_error_stacks: bool,
) -> Result<Local<'s, v8::Value>, CrossRealmCloneFail> {
    let seen = v8::Map::new(scope);
    let mut enc = WireEncoder::new(EncodeMode::InRealm, "structuredClone");
    let root = enc
        .encode_val(scope, top_global, value, seen, 0)
        .ok_or(CrossRealmCloneFail::Serialize)?;
    if (enc.has_opfs_handle && !same_origin) || (enc.has_wasm_module && !same_site) {
        return Err(CrossRealmCloneFail::Deserialize);
    }
    let payload = WirePayload {
        nodes: enc.nodes,
        root,
        ports: Vec::new(),
        stream_ports: Vec::new(),
    };
    if let Some(ctx) = target_ctx {
        let decoded_g = {
            v8::scope!(let hs, scope);
            let cscope = &mut v8::ContextScope::new(hs, ctx);
            let cg = ctx.global(cscope);
            let opaque_l: Vec<Local<v8::Value>> =
                enc.opaque.iter().map(|v| Local::new(cscope, *v)).collect();
            decode_payload_opts(
                cscope,
                cg,
                &payload,
                &[],
                &[],
                &opaque_l,
                MAX_IN_REALM_DEPTH,
                strip_error_stacks,
            )
            .map(|v| v8::Global::new(cscope, v))
        };
        return decoded_g
            .map(|g| Local::new(scope, &g))
            .ok_or(CrossRealmCloneFail::Deserialize);
    }
    decode_payload_opts(
        scope,
        top_global,
        &payload,
        &[],
        &[],
        &enc.opaque,
        MAX_IN_REALM_DEPTH,
        strip_error_stacks,
    )
    .ok_or(CrossRealmCloneFail::Deserialize)
}

pub(super) fn serialize_for_storage_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
) -> WirePayload {
    let seen = v8::Map::new(scope);
    let mut enc = WireEncoder::new(EncodeMode::Storage, "structuredClone");
    let root = enc
        .encode_val(scope, global, value, seen, 0)
        .unwrap_or(WireVal::Undefined);
    WirePayload {
        nodes: enc.nodes,
        root,
        ports: Vec::new(),
        stream_ports: Vec::new(),
    }
}
