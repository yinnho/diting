//! Unified Structured Clone & Transfer Codec (`v0.15.0`, consolidated in Wave K4).
//!
//! Single canonical cycle-safe graph serializer/deserializer powering ALL three
//! structured-clone surfaces across the engine:
//! 1. Cross-Isolate `Worker.postMessage`, `MessagePort.postMessage`, and
//!    `BroadcastChannel.postMessage` ([`serialize_wire_value`] / [`deserialize_wire_value`]);
//! 2. In-realm `structuredClone(val, opts)` and same-realm `postMessage`
//!    ([`clone_in_realm_with_transfer_ports`]);
//! 3. IndexedDB cycle-safe persistence ([`serialize_for_storage`] / [`deserialize_storage_payload`]).
//!
//! Preserves cyclic & shared references, multi-view `ArrayBuffer` sharing,
//! fixed & resizable `ArrayBuffer` + length-tracking views, sender detachment
//! committed only after full validation, lossless WTF-16 strings, arbitrary-precision
//! `BigInt`, boxed primitives, `Date`, `RegExp`, `Blob`, `File`, `FileList`,
//! `ImageData`, `ImageBitmap`, `OffscreenCanvas`, `DOMRect*`, `DOMPoint*`,
//! `DOMException`, `Error` (`cause`, `stack`), OPFS `FileSystemHandle`s,
//! `SharedArrayBuffer` (in-realm COI / IDB snapshot), `ReadableStream` transfer,
//! and custom clone hooks (`CryptoKey`).

mod decode;
mod encode;
mod extra;
pub(crate) mod stream_transfer;

use std::sync::Arc;
use v8::Local;

use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::fetch::blob_form::{get_prop, v8_str};
use crate::webidl::worker::clone_helpers::{sc_intrinsic_fn, sc_intrinsic_obj};
use crate::worker_bridge::CrossThreadPortEndpoint;

pub type NodeId = usize;

pub(super) const MAX_WIRE_DEPTH: usize = 128;
pub(super) const MAX_IN_REALM_DEPTH: usize = 256;
pub(super) const MAX_WIRE_NODES: usize = 100_000;
pub(super) const MAX_WIRE_BYTES: usize = 64 * 1024 * 1024;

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
    pub(crate) fn ctor_name(self) -> &'static str {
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

    pub(crate) fn from_ctor_name(name: &str) -> Self {
        match name {
            "Int8Array" => Self::Int8,
            "Uint8ClampedArray" => Self::Uint8Clamped,
            "Int16Array" => Self::Int16,
            "Uint16Array" => Self::Uint16,
            "Int32Array" => Self::Int32,
            "Uint32Array" => Self::Uint32,
            "Float16Array" => Self::Float16,
            "Float32Array" => Self::Float32,
            "Float64Array" => Self::Float64,
            "BigInt64Array" => Self::BigInt64,
            "BigUint64Array" => Self::BigUint64,
            _ => Self::Uint8,
        }
    }

    pub(crate) fn bytes_per_element(self) -> usize {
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
    /// Cross-Isolate zero-copy `SharedArrayBuffer` backed by V8's thread-safe
    /// `v8::SharedRef<v8::BackingStore>`. Requires `crossOriginIsolated` on
    /// both sender and receiver realms.
    SharedArrayBuffer(v8::SharedRef<v8::BackingStore>),
    /// Resizable `ArrayBuffer` encoded via V8 `ValueSerializer` to preserve
    /// `maxByteLength` across realms and threads.
    ResizableArrayBuffer(Arc<[u8]>),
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
    /// View backed by a resizable `ArrayBuffer`, encoded via V8 `ValueSerializer`
    /// with transfer-id 0 to preserve `is_length_tracking` and OOB validation.
    ResizableView {
        buf_node: NodeId,
        v8_bytes: Arc<[u8]>,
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
    FileList {
        items: Vec<WireVal>,
    },
    ImageData {
        width: u32,
        height: u32,
        data: Arc<[u8]>,
    },
    ImageBitmap {
        width: f64,
        height: f64,
        rgba: Option<Arc<[u8]>>,
    },
    /// `WebAssembly.Module` — serializable for `BroadcastChannel`/`MessagePort`,
    /// fails cross-agent-cluster deserialization (`messageerror` with `data: null`).
    WasmModule,
    /// `CryptoKey` — `[SecureContext]`-only; fails deserialization (`messageerror`)
    /// when delivered to a non-secure context (`!isSecureContext`).
    CryptoKey {
        key_type: String,
        extractable: bool,
        algorithm_json: String,
        usages: Vec<String>,
        material: Arc<[u8]>,
    },
    OffscreenCanvas {
        width: f64,
        height: f64,
    },
    DomRect {
        readonly: bool,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
    DomPoint {
        readonly: bool,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
    },
    DomMatrix {
        readonly: bool,
        is_2d: bool,
        values: [f64; 16],
    },
    DomException {
        name: String,
        message: Arc<[u16]>,
    },
    ToolExecutionError {
        message: Arc<[u16]>,
        cause: WireVal,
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
    /// Cross-Isolate transferred `ReadableStream` backed by an internal
    /// [`CrossThreadPortEndpoint`] in [`WirePayload::stream_ports`].
    TransferredReadableStream(usize),
    /// Cross-Isolate transferred `WritableStream` backed by an internal
    /// [`CrossThreadPortEndpoint`] in [`WirePayload::stream_ports`].
    TransferredWritableStream(usize),
    /// Cross-Isolate transferred `TransformStream` backed by two internal
    /// [`CrossThreadPortEndpoint`]s `(readable_port_idx, writable_port_idx)`.
    TransferredTransformStream(usize, usize),
    /// In-realm opaque object reference (only produced by
    /// [`clone_in_realm_with_transfer_ports`] for same-realm `SharedArrayBuffer`,
    /// SAB-backed views, transferred `ReadableStream`, same-realm `MessagePort`,
    /// and custom `diting#g:clone_hooks` like `CryptoKey`).
    InRealmOpaque(usize),
}

pub struct WirePayload {
    pub nodes: Vec<WireNode>,
    pub root: WireVal,
    pub ports: Vec<Arc<CrossThreadPortEndpoint>>,
    pub stream_ports: Vec<Arc<CrossThreadPortEndpoint>>,
}

impl WirePayload {
    /// Clone a port-free payload (e.g. for `BroadcastChannel` fan-out).
    pub fn try_clone_without_ports(&self) -> Option<Self> {
        if !self.ports.is_empty() || !self.stream_ports.is_empty() {
            return None;
        }
        Some(Self {
            nodes: self.nodes.clone(),
            root: self.root.clone(),
            ports: Vec::new(),
            stream_ports: Vec::new(),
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
            .saturating_add(
                self.ports
                    .len()
                    .saturating_add(self.stream_ports.len())
                    .saturating_mul(64),
            );
        for n in &self.nodes {
            let add = match n {
                WireNode::ArrayBuffer(b)
                | WireNode::ResizableArrayBuffer(b)
                | WireNode::ImageData { data: b, .. } => b.len(),
                WireNode::SharedArrayBuffer(bs) => bs.byte_length(),
                WireNode::ImageBitmap { rgba, .. } => rgba.as_ref().map_or(0, |b| b.len()),
                WireNode::WasmModule => 64,
                WireNode::CryptoKey {
                    key_type,
                    algorithm_json,
                    material,
                    ..
                } => key_type
                    .len()
                    .saturating_add(algorithm_json.len())
                    .saturating_add(material.len()),
                WireNode::ResizableView { v8_bytes, .. } => v8_bytes.len(),
                WireNode::Blob { bytes, mime } => bytes.len().saturating_add(mime.len()),
                WireNode::File {
                    bytes, mime, name, ..
                } => bytes
                    .len()
                    .saturating_add(mime.len())
                    .saturating_add(name.len().saturating_mul(2)),
                WireNode::FileList { items } => items
                    .iter()
                    .fold(0usize, |a, v| a.saturating_add(val_bytes(v))),
                WireNode::BoxedString(u) => u.len().saturating_mul(2),
                WireNode::BoxedBigInt { words, .. } => words.len().saturating_mul(8),
                WireNode::RegExp { source, flags } => {
                    source.len().saturating_mul(2).saturating_add(flags.len())
                }
                WireNode::DomException { name, message } => {
                    name.len().saturating_add(message.len().saturating_mul(2))
                }
                WireNode::ToolExecutionError { message, cause } => message
                    .len()
                    .saturating_mul(2)
                    .saturating_add(val_bytes(cause)),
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

// ============================================================================
// Public entry points
// ============================================================================

/// Serialize `value` + `transfer_or_opts` on the sender Isolate for cross-Isolate
/// transport, committing `ArrayBuffer` detachment and `MessagePort` bridging
/// only once the entire graph passes structured-clone validation.
pub fn serialize_wire_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
    forbid_ports: &[Local<'_, v8::Object>],
) -> Option<WirePayload> {
    encode::serialize_wire_value_impl(
        scope,
        global,
        value,
        transfer_or_opts,
        allow_seq,
        forbid_ports,
    )
}

/// Reconstruct a [`WirePayload`] inside the receiving Isolate, returning
/// `(deserialized_data, received_ports_array)`.
pub fn deserialize_wire_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    payload: WirePayload,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Array>)> {
    decode::deserialize_wire_value_impl(scope, global, payload)
}

/// Same-realm `structuredClone(value, opts)` & in-realm `postMessage(value, transfer)`
/// powered by the single canonical `WireEncoder` + `decode` graph engine.
pub(crate) fn clone_in_realm_with_transfer_ports<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Array>)> {
    encode::clone_in_realm_with_options_impl(
        scope,
        global,
        value,
        transfer_or_opts,
        allow_seq,
        None,
    )
    .map(|(v, p, _)| (v, p))
}

/// Same-isolate structured clone that also accepts a destination window
/// (`target_win`, e.g. for `iframe.contentWindow.postMessage` or
/// `MessagePort.postMessage`) and reports whether the cloned graph contained
/// a `WebAssembly.Module` (for cross-site `messageerror` enforcement).
pub(crate) fn clone_in_realm_with_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
    target_win: Option<Local<'_, v8::Object>>,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Array>, bool)> {
    encode::clone_in_realm_with_options_impl(
        scope,
        global,
        value,
        transfer_or_opts,
        allow_seq,
        target_win,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CrossRealmCloneFail {
    /// Serialization failed (uncloneable value, throwing getter, depth/budget).
    Serialize,
    /// Deserialization failed in the target realm (cross-origin OPFS handle,
    /// cross-site `WebAssembly.Module`, or unexposed interface).
    Deserialize,
}

/// Structured-clones `value` using `top_global` for canonical host brand checks,
/// enforces cross-origin `OpfsHandle` / cross-site `WebAssembly.Module` rules,
/// and decodes directly inside `target_ctx` (or `scope` when `None`), optionally
/// stripping `.stack` from all decoded `Error` objects.
#[allow(clippy::too_many_arguments)]
pub(crate) fn clone_between_realms<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    target_ctx: Option<Local<'s, v8::Context>>,
    value: Local<'s, v8::Value>,
    same_origin: bool,
    same_site: bool,
    strip_error_stacks: bool,
) -> Result<Local<'s, v8::Value>, CrossRealmCloneFail> {
    encode::clone_between_realms_impl(
        scope,
        top_global,
        target_ctx,
        value,
        same_origin,
        same_site,
        strip_error_stacks,
    )
}

/// Serialize a live JS value into a cycle-safe [`WirePayload`] for IndexedDB
/// persistence (`SharedArrayBuffer` bytes snapshotted as `ArrayBuffer`; never
/// throws on already-validated storage records).
pub(crate) fn serialize_for_storage<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
) -> WirePayload {
    encode::serialize_for_storage_impl(scope, global, value)
}

/// Reconstruct a live JS value from an IndexedDB [`WirePayload`].
pub(crate) fn deserialize_storage_payload<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    payload: WirePayload,
) -> Local<'s, v8::Value> {
    decode::deserialize_wire_value_impl(scope, global, payload)
        .map(|(v, _)| v)
        .unwrap_or_else(|| v8::undefined(scope).into())
}

// ============================================================================
// Shared internal helpers
// ============================================================================

pub(crate) fn read_wtf16(scope: &v8::Isolate, s: Local<'_, v8::String>) -> Arc<[u16]> {
    let len = s.length();
    let mut buf = vec![0u16; len];
    s.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    buf.into()
}

pub(crate) fn make_wtf16<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    units: &[u16],
) -> Local<'s, v8::String> {
    v8::String::new_from_two_byte(scope, units, v8::NewStringType::Normal)
        .unwrap_or_else(|| v8::String::empty(scope))
}

pub(super) fn copy_ab_bytes(ab: Local<'_, v8::ArrayBuffer>) -> Vec<u8> {
    let store = ab.get_backing_store();
    let len = store.byte_length();
    let mut out = vec![0u8; len];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = store[i].get();
    }
    out
}

pub(super) fn make_ab_from_bytes<'s>(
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

pub(super) fn throw_range_err(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = v8_str(scope, msg);
    let err = v8::Exception::range_error(scope, m);
    scope.throw_exception(err);
}

pub(super) fn get_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    sc_intrinsic_fn(scope, global, name).or_else(|| {
        get_prop(scope, global, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    })
}

pub(super) fn get_ctor_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    sc_intrinsic_obj(scope, global, name).or_else(|| {
        get_prop(scope, global, name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    })
}

pub(super) struct ScSerializerDelegate;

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

pub(super) struct ScSabSerializerDelegate;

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

pub(super) struct ScDeserializerDelegate;
impl v8::ValueDeserializerImpl for ScDeserializerDelegate {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webidl::fetch::blob_form::set_prop;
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
                    stream_ports: Vec::new(),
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
                stream_ports: Vec::new(),
            };
            assert!(deserialize_wire_value(scope, global, huge).is_none());
        });
    }
}
