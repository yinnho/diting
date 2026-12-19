//! Cross-Isolate Structured Clone & Transfer Wire Codec (`v0.15.0`).
//!
//! Serializes arbitrary cloneable JS values and transferables (`ArrayBuffer`,
//! `MessagePort`) from one `v8::Isolate` into a thread-safe Rust [`WirePayload`]
//! graph and reconstructs them inside another `v8::Isolate`, preserving:
//! - Cyclic & shared object/Array/Map/Set references;
//! - Multiple TypedArray / DataView views sharing the same `ArrayBuffer`;
//! - `ArrayBuffer` transfer & sender detachment (committed only after full
//!   graph validation succeeds, per HTML StructuredSerializeWithTransfer);
//! - `MessagePort` transfer across OS threads (preserving `e.data.port === e.ports[i]`
//!   and queued pre-transfer messages);
//! - Lossless WTF-16 strings (preserving lone surrogates), arbitrary-precision
//!   `BigInt`, boxed primitives, `Date`, `RegExp`, `Blob`, `File`, `ImageData`,
//!   `DOMException`, `Error` (`cause`, `stack`), and OPFS `FileSystemHandle`s.

use std::sync::Arc;
use v8::Local;

use crate::webidl::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::convert::{new_dom_exception, throw_dom_exception, throw_type_error};
use crate::worker_bridge::CrossThreadPortEndpoint;

pub type NodeId = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypedArrayKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float16,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

impl TypedArrayKind {
    fn ctor_name(self) -> &'static str {
        match self {
            Self::Int8 => "Int8Array",
            Self::Uint8 => "Uint8Array",
            Self::Uint8Clamped => "Uint8ClampedArray",
            Self::Int16 => "Int16Array",
            Self::Uint16 => "Uint16Array",
            Self::Int32 => "Int32Array",
            Self::Uint32 => "Uint32Array",
            Self::Float16 => "Float16Array",
            Self::Float32 => "Float32Array",
            Self::Float64 => "Float64Array",
            Self::BigInt64 => "BigInt64Array",
            Self::BigUint64 => "BigUint64Array",
        }
    }

    fn bytes_per_element(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
        }
    }
}

#[derive(Clone, Debug)]
pub enum WireVal {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    BigInt { sign_bit: bool, words: Vec<u64> },
    Str(Arc<[u16]>),
    Node(NodeId),
}

#[derive(Clone)]
pub enum WireNode {
    ArrayBuffer(Arc<[u8]>),
    TypedArray {
        kind: TypedArrayKind,
        buf_node: NodeId,
        byte_offset: usize,
        elem_len: usize,
    },
    DataView {
        buf_node: NodeId,
        byte_offset: usize,
        byte_len: usize,
    },
    BoxedBool(bool),
    BoxedNumber(f64),
    BoxedString(Arc<[u16]>),
    BoxedBigInt {
        sign_bit: bool,
        words: Vec<u64>,
    },
    Date(f64),
    RegExp {
        source: Arc<[u16]>,
        flags: String,
    },
    Blob {
        bytes: Arc<[u8]>,
        mime: String,
    },
    File {
        bytes: Arc<[u8]>,
        mime: String,
        name: Arc<[u16]>,
        last_modified: f64,
    },
    ImageData {
        width: u32,
        height: u32,
        data: Arc<[u8]>,
    },
    DomException {
        name: String,
        message: Arc<[u16]>,
    },
    Error {
        ctor: String,
        has_message: bool,
        message: Arc<[u16]>,
        stack: Option<Arc<[u16]>>,
        cause: Option<WireVal>,
    },
    OpfsHandle {
        origin: String,
        path: String,
        kind: String,
    },
    Array {
        len: u32,
        entries: Vec<(WireVal, WireVal)>,
    },
    Object {
        props: Vec<(Arc<[u16]>, WireVal)>,
    },
    Map {
        entries: Vec<(WireVal, WireVal)>,
    },
    Set {
        items: Vec<WireVal>,
    },
    TransferredPort(usize),
}

pub struct WirePayload {
    pub nodes: Vec<WireNode>,
    pub root: WireVal,
    pub ports: Vec<Arc<CrossThreadPortEndpoint>>,
}

impl WirePayload {
    /// Clone a port-free payload (e.g. for `BroadcastChannel` fan-out).
    pub fn try_clone_without_ports(&self) -> Option<Self> {
        if !self.ports.is_empty() {
            return None;
        }
        Some(Self {
            nodes: self.nodes.clone(),
            root: self.root.clone(),
            ports: Vec::new(),
        })
    }

    /// Approximate heap byte footprint for cross-thread queue accounting.
    pub fn approx_bytes(&self) -> usize {
        fn val_bytes(v: &WireVal) -> usize {
            match v {
                WireVal::Str(u) => u.len().saturating_mul(2),
                WireVal::BigInt { words, .. } => words.len().saturating_mul(8),
                _ => 16,
            }
        }
        let mut total = val_bytes(&self.root)
            .saturating_add(self.nodes.len().saturating_mul(32))
            .saturating_add(self.ports.len().saturating_mul(64));
        for n in &self.nodes {
            let add = match n {
                WireNode::ArrayBuffer(b) | WireNode::ImageData { data: b, .. } => b.len(),
                WireNode::Blob { bytes, mime } => bytes.len().saturating_add(mime.len()),
                WireNode::File {
                    bytes, mime, name, ..
                } => bytes
                    .len()
                    .saturating_add(mime.len())
                    .saturating_add(name.len().saturating_mul(2)),
                WireNode::BoxedString(u) => u.len().saturating_mul(2),
                WireNode::BoxedBigInt { words, .. } => words.len().saturating_mul(8),
                WireNode::RegExp { source, flags } => {
                    source.len().saturating_mul(2).saturating_add(flags.len())
                }
                WireNode::DomException { name, message } => {
                    name.len().saturating_add(message.len().saturating_mul(2))
                }
                WireNode::Error {
                    ctor,
                    message,
                    stack,
                    cause,
                    ..
                } => ctor
                    .len()
                    .saturating_add(message.len().saturating_mul(2))
                    .saturating_add(stack.as_ref().map_or(0, |s| s.len().saturating_mul(2)))
                    .saturating_add(cause.as_ref().map_or(0, val_bytes)),
                WireNode::OpfsHandle { origin, path, kind } => origin
                    .len()
                    .saturating_add(path.len())
                    .saturating_add(kind.len()),
                WireNode::Array { entries, .. } | WireNode::Map { entries } => {
                    entries.iter().fold(0usize, |a, (k, v)| {
                        a.saturating_add(val_bytes(k)).saturating_add(val_bytes(v))
                    })
                }
                WireNode::Object { props } => props.iter().fold(0usize, |a, (k, v)| {
                    a.saturating_add(k.len().saturating_mul(2))
                        .saturating_add(val_bytes(v))
                }),
                WireNode::Set { items } => items
                    .iter()
                    .fold(0usize, |a, v| a.saturating_add(val_bytes(v))),
                _ => 0,
            };
            total = total.saturating_add(add);
        }
        total.max(64)
    }
}

fn read_wtf16(scope: &v8::Isolate, s: Local<'_, v8::String>) -> Arc<[u16]> {
    let len = s.length();
    let mut buf = vec![0u16; len];
    s.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    buf.into()
}

fn make_wtf16<'s>(scope: &mut v8::PinScope<'s, '_>, units: &[u16]) -> Local<'s, v8::String> {
    v8::String::new_from_two_byte(scope, units, v8::NewStringType::Normal)
        .unwrap_or_else(|| v8::String::empty(scope))
}

fn wtf16_equals_ascii(units: &[u16], ascii: &str) -> bool {
    units.len() == ascii.len()
        && units
            .iter()
            .zip(ascii.bytes())
            .all(|(&u, b)| u == u16::from(b))
}

fn copy_ab_bytes(ab: Local<'_, v8::ArrayBuffer>) -> Vec<u8> {
    let store = ab.get_backing_store();
    let len = store.byte_length();
    let mut out = vec![0u8; len];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = store[i].get();
    }
    out
}

fn make_ab_from_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: &[u8],
) -> Local<'s, v8::ArrayBuffer> {
    let ab = v8::ArrayBuffer::new(scope, bytes.len());
    if !bytes.is_empty() {
        let store = ab.get_backing_store();
        for (i, &b) in bytes.iter().enumerate() {
            store[i].set(b);
        }
    }
    ab
}

struct ParsedTransfers<'s> {
    abs: Vec<Local<'s, v8::ArrayBuffer>>,
    ports: Vec<Local<'s, v8::Object>>,
}

fn parse_transfer_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    raw_opt: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
    forbid_ports: &[Local<'_, v8::Object>],
) -> Option<ParsedTransfers<'s>> {
    let Some(raw) = raw_opt.filter(|v| !v.is_null_or_undefined()) else {
        return Some(ParsedTransfers {
            abs: Vec::new(),
            ports: Vec::new(),
        });
    };
    let Ok(obj) = Local::<v8::Object>::try_from(raw) else {
        throw_type_error(
            scope,
            "Failed to execute 'postMessage': Second argument is not an object.",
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
        if tv.is_null_or_undefined() {
            return Some(ParsedTransfers {
                abs: Vec::new(),
                ports: Vec::new(),
            });
        }
        tv
    };
    let Ok(seq_obj) = Local::<v8::Object>::try_from(seq_val) else {
        throw_type_error(
            scope,
            "Failed to execute 'postMessage': transfer list is not iterable.",
        );
        return None;
    };
    let Some(iter_fn) = seq_obj
        .get(scope, iter_sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        throw_type_error(
            scope,
            "Failed to execute 'postMessage': transfer list is not iterable.",
        );
        return None;
    };
    let iter_obj = iter_fn
        .call(scope, seq_obj.into(), &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mp_ctor = get_prop(scope, global, "MessagePort")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let seen_tx = v8::Set::new(scope);
    let mut abs = Vec::new();
    let mut ports = Vec::new();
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
                "Failed to execute 'postMessage': Transfer list exceeds maximum length.",
            );
            return None;
        }
        let item = get_prop(scope, step, "value")?;
        if !item.is_object() || item.is_null() {
            throw_type_error(
                scope,
                "Failed to execute 'postMessage': Transfer list item is not an object.",
            );
            return None;
        }
        if seen_tx.has(scope, item).unwrap_or(false) {
            throw_dom_exception(
                scope,
                "Failed to execute 'postMessage': Transfer list contains duplicate transferable.",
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
                        "Failed to execute 'postMessage': ArrayBuffer in transfer list is already detached.",
                        "DataCloneError",
                    );
                    return None;
                }
                abs.push(ab);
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
                    if crate::webidl::message_port_d1k::is_port_neutered(scope, global, po) {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'postMessage': MessagePort in transfer list is already detached.",
                            "DataCloneError",
                        );
                        return None;
                    }
                    ports.push(po);
                    continue;
                }
            }
        }
        throw_dom_exception(
            scope,
            "Failed to execute 'postMessage': Value in transfer list is not transferable.",
            "DataCloneError",
        );
        return None;
    }
    Some(ParsedTransfers { abs, ports })
}

fn throw_range_err(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = v8_str(scope, msg);
    let err = v8::Exception::range_error(scope, m);
    scope.throw_exception(err);
}

fn get_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    get_prop(scope, global, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

const MAX_WIRE_DEPTH: usize = 128;
const MAX_WIRE_NODES: usize = 100_000;
const MAX_WIRE_BYTES: usize = 64 * 1024 * 1024;

struct WireEncoder {
    nodes: Vec<WireNode>,
    total_bytes: usize,
}

impl WireEncoder {
    fn charge_bytes(&mut self, scope: &mut v8::PinScope<'_, '_>, add: usize) -> Option<()> {
        let next = self.total_bytes.saturating_add(add);
        if next > MAX_WIRE_BYTES {
            throw_range_err(
                scope,
                "Failed to execute 'postMessage': Serialized payload exceeds maximum byte budget.",
            );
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
            throw_range_err(
                scope,
                "Failed to execute 'postMessage': Serialized object graph exceeds maximum node count.",
            );
            return None;
        }
        let id = self.nodes.len();
        self.nodes.push(placeholder);
        Some(id)
    }

    fn alloc_and_mark<'s>(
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

    fn encode_ab<'s>(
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
            throw_dom_exception(
                scope,
                "Failed to execute 'postMessage': An ArrayBuffer is detached and could not be cloned.",
                "DataCloneError",
            );
            return None;
        }
        self.charge_bytes(scope, ab.byte_length())?;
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
    fn try_encode_leaf<'s>(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        global: Local<'_, v8::Object>,
        val: Local<'s, v8::Value>,
        seen: Local<'_, v8::Map>,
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
            || val.is_shared_array_buffer()
            || !val.is_object()
        {
            throw_dom_exception(
                scope,
                "Failed to execute 'postMessage': value could not be cloned.",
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

        // ArrayBufferView (DataView / TypedArray)
        if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
            let off = view.byte_offset();
            let blen = view.byte_length();
            let Some(ab) = view.buffer(scope) else {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'postMessage': ArrayBufferView buffer unavailable.",
                    "DataCloneError",
                );
                return Err(());
            };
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

        // ArrayBuffer
        if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
            let id = self.encode_ab(scope, ab, seen).ok_or(())?;
            return Ok(Some(WireVal::Node(id)));
        }

        // OPFS FileSystemHandle (verified via unforgeable v8::Private slots)
        if let Some((origin, path, kind)) =
            crate::webidl::opfs_d1q::read_opfs_handle_meta(scope, obj)
        {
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

        // File
        if get_ctor(scope, global, "File")
            .is_some_and(|fc| val.instance_of(scope, fc.into()).unwrap_or(false))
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
            .is_some_and(|bc| val.instance_of(scope, bc.into()).unwrap_or(false))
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
            .is_some_and(|ic| val.instance_of(scope, ic.into()).unwrap_or(false))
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

        // DOMException (must run before generic Error / EventTarget checks)
        if get_prop(scope, global, "DOMException")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|dc| val.instance_of(scope, dc).unwrap_or(false))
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

        // Reject Window, DOM Node, un-transferred MessagePort, and non-serializable WebIDL objects
        if obj.strict_equals(global.into())
            || get_prop(scope, obj, "_isIframeWin").is_some_and(|v| v.boolean_value(scope))
            || get_prop(scope, global, "Node")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|nc| val.instance_of(scope, nc).unwrap_or(false))
            || get_prop(scope, global, "MessagePort")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|mc| val.instance_of(scope, mc).unwrap_or(false))
            || crate::webidl::worker_net_d1m::is_uncloneable_platform_obj(scope, global, obj, val)
        {
            throw_dom_exception(
                scope,
                "Failed to execute 'postMessage': object could not be cloned.",
                "DataCloneError",
            );
            return Err(());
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
    fn encode_error<'s>(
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
        let mk = v8_str(scope, "message");
        let has_own_msg = obj.has_own_property(scope, mk.into()).unwrap_or(false);
        let msg_opt =
            get_prop(scope, obj, "message").filter(|v| !v.is_undefined() && !v.is_symbol());
        let (has_message, message) = if has_own_msg {
            let s = msg_opt
                .unwrap_or_else(|| v8_str(scope, "").into())
                .to_string(scope)?;
            (true, self.read_charged_wtf16(scope, s)?)
        } else if let Some(mv) = msg_opt {
            let s = mv.to_string(scope)?;
            if s.length() == 0 {
                (false, Arc::from([]))
            } else {
                (true, self.read_charged_wtf16(scope, s)?)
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
    fn alloc_empty_node<'s>(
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

    fn encode_val<'s>(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        global: Local<'_, v8::Object>,
        val: Local<'s, v8::Value>,
        seen: Local<'_, v8::Map>,
        depth: usize,
    ) -> Option<WireVal> {
        if depth >= MAX_WIRE_DEPTH {
            throw_range_err(scope, "Maximum call stack size exceeded");
            return None;
        }
        match self.try_encode_leaf(scope, global, val, seen) {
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
            || get_prop(scope, global, "Error")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|ec| val.instance_of(scope, ec).unwrap_or(false));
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

/// Serialize `value` + `transfer_or_opts` on the sender Isolate, committing
/// `ArrayBuffer` detachment and `MessagePort` cross-thread bridging only once
/// the entire graph passes structured-clone validation.
pub fn serialize_wire_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
    forbid_ports: &[Local<'_, v8::Object>],
) -> Option<WirePayload> {
    let tx = parse_transfer_list(scope, global, transfer_or_opts, allow_seq, forbid_ports)?;
    let seen = v8::Map::new(scope);
    let mut enc = WireEncoder {
        nodes: Vec::new(),
        total_bytes: 0,
    };

    // Pre-assign transferred MessagePorts in `seen` so references inside `value`
    // (`{ port: ch.port2 }`) resolve to the exact `MessageEvent.ports[idx]` object.
    for (port_idx, port_obj) in tx.ports.iter().enumerate() {
        let node_id = enc.alloc_placeholder(scope, WireNode::TransferredPort(port_idx))?;
        let id_v = v8::Integer::new_from_unsigned(scope, node_id as u32);
        let pv: Local<v8::Value> = (*port_obj).into();
        let _ = seen.set(scope, pv, id_v.into());
    }

    let root = enc.encode_val(scope, global, value, seen, 0)?;

    // Ensure every transferred ArrayBuffer is detached even if not referenced inside `value`.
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

    // Bridge transferred MessagePorts into cross-thread endpoints (capturing any
    // pre-transfer queued messages before neutering the sender ports).
    let bridged_ports = crate::webidl::message_port_d1k::bridge_ports_for_cross_thread_transfer(
        scope, global, &tx.ports,
    )?;

    // Commit ArrayBuffer detachment on sender Isolate.
    for ab in tx.abs {
        let _ = ab.detach(None);
    }

    Some(WirePayload {
        nodes: enc.nodes,
        root,
        ports: bridged_ports,
    })
}

/// Reconstruct a [`WirePayload`] inside the receiving Isolate, returning
/// `(deserialized_data, received_ports_array)`.
pub fn deserialize_wire_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    payload: WirePayload,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Array>)> {
    if payload.nodes.len() > MAX_WIRE_NODES || payload.approx_bytes() > MAX_WIRE_BYTES {
        return None;
    }
    let mut built: Vec<Option<Local<'s, v8::Value>>> = vec![None; payload.nodes.len()];
    let mut rx_ports: Vec<Local<'s, v8::Object>> = Vec::with_capacity(payload.ports.len());
    for ep in &payload.ports {
        rx_ports.push(
            crate::webidl::message_port_d1k::materialize_cross_thread_port(
                scope,
                global,
                ep.clone(),
            )?,
        );
    }
    let root_val = decode_val(
        scope,
        global,
        &payload.root,
        &payload.nodes,
        &rx_ports,
        &mut built,
        0,
    )?;
    let ports_arr = v8::Array::new(scope, rx_ports.len() as i32);
    for (i, p) in rx_ports.iter().enumerate() {
        ports_arr.set_index(scope, i as u32, (*p).into());
    }
    Some((root_val, ports_arr))
}

fn decode_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: &WireVal,
    nodes: &[WireNode],
    rx_ports: &[Local<'s, v8::Object>],
    built: &mut [Option<Local<'s, v8::Value>>],
    depth: usize,
) -> Option<Local<'s, v8::Value>> {
    if depth >= MAX_WIRE_DEPTH {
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
        WireVal::Node(id) => decode_node(scope, global, *id, nodes, rx_ports, built, depth),
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn decode_leaf_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    id: NodeId,
    node: &WireNode,
    nodes: &[WireNode],
    rx_ports: &[Local<'s, v8::Object>],
    built: &mut [Option<Local<'s, v8::Value>>],
    depth: usize,
) -> Option<Local<'s, v8::Value>> {
    let inst: Local<v8::Value> = match node {
        WireNode::ArrayBuffer(bytes) => make_ab_from_bytes(scope, bytes).into(),
        WireNode::TypedArray {
            kind,
            buf_node,
            byte_offset,
            elem_len,
        } => {
            let buf_v = decode_node(scope, global, *buf_node, nodes, rx_ports, built, depth + 1)?;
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
            let buf_v = decode_node(scope, global, *buf_node, nodes, rx_ports, built, depth + 1)?;
            let ctor = get_ctor(scope, global, "DataView")?;
            let off_v = v8::Number::new(scope, *byte_offset as f64);
            let len_v = v8::Number::new(scope, *byte_len as f64);
            ctor.new_instance(scope, &[buf_v, off_v.into(), len_v.into()])?
                .into()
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
        WireNode::DomException { name, message } => {
            let msg_str = String::from_utf16_lossy(message);
            new_dom_exception(scope, &msg_str, name)
        }
        WireNode::OpfsHandle { origin, path, kind } => {
            crate::webidl::opfs_d1q::mint_opfs_handle_value(scope, global, origin, path, kind)?
        }
        WireNode::TransferredPort(port_idx) => (*rx_ports.get(*port_idx)?).into(),
        _ => return None,
    };
    built[id] = Some(inst);
    Some(inst)
}

fn decode_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    id: NodeId,
    nodes: &[WireNode],
    rx_ports: &[Local<'s, v8::Object>],
    built: &mut [Option<Local<'s, v8::Value>>],
    depth: usize,
) -> Option<Local<'s, v8::Value>> {
    if depth >= MAX_WIRE_DEPTH {
        throw_range_err(scope, "Maximum call stack size exceeded");
        return None;
    }
    if let Some(existing) = built.get(id).and_then(|slot| *slot) {
        return Some(existing);
    }
    let node = nodes.get(id)?;
    match node {
        WireNode::Error {
            ctor,
            has_message,
            message,
            stack,
            cause,
        } => {
            let ctor_fn = get_prop(scope, global, ctor)
                .or_else(|| get_prop(scope, global, "Error"))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let err_obj = if *has_message {
                let ms = make_wtf16(scope, message);
                ctor_fn.new_instance(scope, &[ms.into()])?
            } else {
                ctor_fn.new_instance(scope, &[])?
            };
            let err_v: Local<v8::Value> = err_obj.into();
            built[id] = Some(err_v);
            if let Some(st_units) = stack {
                let sk = v8_str(scope, "stack");
                let sv = make_wtf16(scope, st_units);
                let mut d = v8::PropertyDescriptor::new_from_value_writable(sv.into(), true);
                d.set_enumerable(false);
                d.set_configurable(true);
                let _ = err_obj.define_property(scope, sk.into(), &d);
            }
            if let Some(c_wire) = cause {
                let cv = decode_val(scope, global, c_wire, nodes, rx_ports, built, depth + 1)?;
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
            let len_k = v8_str(scope, "length");
            let len_v = v8::Integer::new_from_unsigned(scope, *len);
            let _ = arr.set(scope, len_k.into(), len_v.into());
            let arr_v: Local<v8::Value> = arr.into();
            built[id] = Some(arr_v);
            for (k_wire, v_wire) in entries {
                let kv = decode_val(scope, global, k_wire, nodes, rx_ports, built, depth + 1)?;
                let vv = decode_val(scope, global, v_wire, nodes, rx_ports, built, depth + 1)?;
                if let WireVal::Number(idx_f) = k_wire {
                    let _ = arr.set_index(scope, *idx_f as u32, vv);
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
                let vv = decode_val(scope, global, v_wire, nodes, rx_ports, built, depth + 1)?;
                if wtf16_equals_ascii(k_units, "__proto__") {
                    let mut d = v8::PropertyDescriptor::new_from_value_writable(vv, true);
                    d.set_enumerable(true);
                    d.set_configurable(true);
                    let _ = obj.define_property(scope, kv.into(), &d);
                } else {
                    let _ = obj.set(scope, kv.into(), vv);
                }
            }
            Some(obj_v)
        }
        WireNode::Map { entries } => {
            let m = v8::Map::new(scope);
            let mv: Local<v8::Value> = m.into();
            built[id] = Some(mv);
            for (k_wire, v_wire) in entries {
                let kv = decode_val(scope, global, k_wire, nodes, rx_ports, built, depth + 1)?;
                let vv = decode_val(scope, global, v_wire, nodes, rx_ports, built, depth + 1)?;
                let _ = m.set(scope, kv, vv);
            }
            Some(mv)
        }
        WireNode::Set { items } => {
            let s = v8::Set::new(scope);
            let sv: Local<v8::Value> = s.into();
            built[id] = Some(sv);
            for item_wire in items {
                let iv = decode_val(scope, global, item_wire, nodes, rx_ports, built, depth + 1)?;
                let _ = s.add(scope, iv);
            }
            Some(sv)
        }
        other => decode_leaf_node(scope, global, id, other, nodes, rx_ports, built, depth),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_runtime::Vm;

    #[test]
    fn structured_clone_enforces_depth_byte_budget_and_shared_array_buffer_rejection() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            // 1a. Deeply nested object near limit (MAX_WIRE_DEPTH - 2) round-trips without stack overflow.
            let near_limit = {
                let mut cur = v8::Object::new(scope);
                for _ in 0..(MAX_WIRE_DEPTH - 2) {
                    let next = v8::Object::new(scope);
                    set_prop(scope, next, "child", cur.into());
                    cur = next;
                }
                cur
            };
            let ok_payload =
                serialize_wire_value(scope, global, near_limit.into(), None, true, &[])
                    .expect("near-limit depth should serialize cleanly without stack overflow");
            assert!(
                deserialize_wire_value(scope, global, ok_payload).is_some(),
                "near-limit depth should deserialize cleanly without stack overflow"
            );

            // 1b. Deeply nested object (> MAX_WIRE_DEPTH = 128) throws RangeError cleanly.
            let deep = {
                let mut cur = v8::Object::new(scope);
                for _ in 0..(MAX_WIRE_DEPTH + 10) {
                    let next = v8::Object::new(scope);
                    set_prop(scope, next, "child", cur.into());
                    cur = next;
                }
                cur
            };
            {
                v8::tc_scope!(let tc, scope);
                let res = serialize_wire_value(tc, global, deep.into(), None, true, &[]);
                assert!(res.is_none(), "deep nesting must fail structured clone");
                assert!(tc.has_caught(), "deep nesting must throw RangeError");
                tc.reset();
            }

            // 1c. Crafted deep WirePayload (> MAX_WIRE_DEPTH) throws RangeError on deserialize.
            let deep_len = MAX_WIRE_DEPTH + 5;
            let key: Arc<[u16]> = Arc::from([b'c' as u16]);
            let mut deep_nodes = Vec::with_capacity(deep_len);
            for i in 0..deep_len {
                let props = if i + 1 < deep_len {
                    vec![(key.clone(), WireVal::Node(i + 1))]
                } else {
                    Vec::new()
                };
                deep_nodes.push(WireNode::Object { props });
            }
            {
                v8::tc_scope!(let tc, scope);
                let crafted = WirePayload {
                    nodes: deep_nodes,
                    root: WireVal::Node(0),
                    ports: Vec::new(),
                };
                assert!(deserialize_wire_value(tc, global, crafted).is_none());
                assert!(tc.has_caught());
                tc.reset();
            }

            // 2. Oversized payload (> MAX_WIRE_BYTES = 64 MiB) is rejected cleanly.
            let big_ab = v8::ArrayBuffer::new(scope, MAX_WIRE_BYTES + 1);
            {
                v8::tc_scope!(let tc, scope);
                let res = serialize_wire_value(tc, global, big_ab.into(), None, true, &[]);
                assert!(res.is_none(), "payload > 64 MiB must be rejected");
                assert!(tc.has_caught(), "oversized payload must throw RangeError");
                tc.reset();
            }

            // 3. SharedArrayBuffer is rejected (never silently cloned as plain `{}`).
            if let Some(sab_ctor) = get_ctor(scope, global, "SharedArrayBuffer") {
                let sz = v8::Integer::new(scope, 16);
                if let Some(sab) = sab_ctor.new_instance(scope, &[sz.into()]) {
                    v8::tc_scope!(let tc, scope);
                    let res = serialize_wire_value(tc, global, sab.into(), None, true, &[]);
                    assert!(res.is_none(), "SharedArrayBuffer must throw DataCloneError");
                    assert!(tc.has_caught());
                    tc.reset();
                }
            }

            // 4. deserialize_wire_value rejects payloads exceeding MAX_WIRE_NODES.
            let huge = WirePayload {
                nodes: vec![WireNode::BoxedBool(true); MAX_WIRE_NODES + 1],
                root: WireVal::Node(0),
                ports: Vec::new(),
            };
            assert!(deserialize_wire_value(scope, global, huge).is_none());
        });
    }
}
