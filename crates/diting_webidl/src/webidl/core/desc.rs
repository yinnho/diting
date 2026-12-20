//! Compact static metadata descriptors for the native WebIDL binding kernel.
//!
//! Every interface, prototype member, static member, constant, symbol, alias,
//! and stub in the browser platform is described as pure `'static` data here.
//! A fixed set of generic `extern "C"` callbacks in [`super::dispatch`] serves
//! the entire table, so adding 1,000 interfaces adds zero `external_refs` and
//! zero proc-macro codegen bloat.

use v8::{FunctionCallbackArguments, Local, ReturnValue};

/// Value slot default — fixes both the default for `undefined` and the slot's
/// WebIDL conversion type for declarative value objects (`DOMRect`,
/// `DOMPoint`, `DOMException`, etc.).
#[derive(Clone, Copy, Debug)]
pub enum SlotDefault {
    Num(f64),
    Str(&'static str),
}

/// Runtime value read from / written to a declarative value-object internal slot.
#[derive(Clone, Debug)]
pub enum SlotVal {
    Num(f64),
    Str(String),
}

impl SlotVal {
    pub fn num(&self) -> f64 {
        match self {
            SlotVal::Num(n) => *n,
            SlotVal::Str(_) => f64::NAN,
        }
    }

    pub fn str(&self) -> &str {
        match self {
            SlotVal::Str(s) => s,
            SlotVal::Num(_) => "",
        }
    }
}

/// One declarative state slot on a value object (also serves as constructor
/// argument & dictionary member of the same name).
#[derive(Clone, Copy, Debug)]
pub struct SlotDesc {
    pub name: &'static str,
    pub default: SlotDefault,
}

/// Property key on a prototype or constructor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKey {
    Str(&'static str),
    Symbol(WellKnownSymbol),
}

/// Well-known ECMAScript symbols used on WebIDL prototypes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WellKnownSymbol {
    Iterator,
    AsyncIterator,
    ToStringTag,
    ToPrimitive,
    Unscopables,
    Match,
    HasInstance,
}

/// V8 PropertyAttribute bitmask mirror (const-constructible without v8 calls).
pub mod attr_flags {
    /// Enumerable, configurable, writable.
    pub const NONE: u8 = 0;
    pub const READ_ONLY: u8 = 1 << 0;
    pub const DONT_ENUM: u8 = 1 << 1;
    pub const DONT_DELETE: u8 = 1 << 2;
    /// Legacy WebIDL constant: `{ writable: false, enumerable: true, configurable: false }`.
    pub const CONST: u8 = READ_ONLY | DONT_DELETE;
    /// Standard `@@toStringTag`: `{ writable: false, enumerable: false, configurable: true }`.
    pub const TO_STRING_TAG: u8 = READ_ONLY | DONT_ENUM;
}

/// Interface-level boolean flags.
#[derive(Clone, Copy, Debug, Default)]
pub struct IfaceFlags(pub u16);

impl IfaceFlags {
    pub const NONE: Self = Self(0);
    /// Expose constructor on `globalThis` (with `DONT_ENUM`).
    pub const WINDOW_EXPOSED: Self = Self(1 << 0);
    /// Prototype chains to `Error.prototype` (e.g. `DOMException`).
    pub const ERROR_LIKE: Self = Self(1 << 1);
    /// Suppress default `@@toStringTag` installation (e.g. when declared explicitly in `proto_members`).
    pub const NO_DEFAULT_TO_STRING_TAG: Self = Self(1 << 2);
    /// Global/legacy interface without constructor on `globalThis` (e.g. namespace or mixin target).
    pub const NAMESPACE_OBJECT: Self = Self(1 << 3);
    /// Transitional Phase B flag: skip constructor creation in `install_segment`,
    /// and instead fill missing prototype/static members onto the already-defined
    /// JS interface via `patch_missing_segment`.
    pub const PATCH_MISSING_ONLY: Self = Self(1 << 4);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// How an interface constructor behaves when invoked with `new`.
#[derive(Clone, Copy)]
pub enum CtorKind {
    /// Throws Chrome's `"Illegal constructor"` (cannot be constructed from JS).
    Illegal,
    /// Declarative value object (like `DOMRect*`, `DOMPoint*`, `DOMException`):
    /// validates `new`, converts positional args into `slots`, writes internal fields.
    ValueSlots {
        arity: u8,
        slots: &'static [SlotDesc],
    },
    /// Custom Rust constructor callback receiving `(scope, args, iface)`.
    Custom { arity: u8, func: CtorFn },
}

/// Spec-safe return value for native Stub members (both sync and Promise-returning).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StubReturn {
    Undefined,
    Null,
    False,
    True,
    Zero,
    EmptyStr,
    Str(&'static str),
    EmptyArray,
    EmptyObject,
    /// `{ supported: false }` — WebCodecs / MediaCapabilities `isConfigSupported` / `decodingInfo`.
    SupportedFalse,
    /// Rejects (for Promise stubs) or throws (for sync stubs) `DOMException("...", "NotSupportedError")`.
    NotSupportedError,
    /// Rejects/throws `DOMException("...", "NotAllowedError")`.
    NotAllowedError,
}

/// Custom Rust callback signatures — all receive `&mut v8::PinScope` and can
/// access isolate `OpState` via [`crate::webidl::with_op_state`] without capturing state.
pub type CtorFn = for<'s, 'i> fn(
    &mut v8::PinScope<'s, 'i>,
    &FunctionCallbackArguments<'s>,
    &'static IfaceDesc,
    &mut ReturnValue<'s, v8::Value>,
);

pub type GetterFn = for<'s, 'i> fn(
    &mut v8::PinScope<'s, 'i>,
    Local<'s, v8::Object>,
    &'static IfaceDesc,
    &'static MemberDesc,
    &mut ReturnValue<'s, v8::Value>,
);

pub type SetterFn = for<'s, 'i> fn(
    &mut v8::PinScope<'s, 'i>,
    Local<'s, v8::Object>,
    Local<'s, v8::Value>,
    &'static IfaceDesc,
    &'static MemberDesc,
);

pub type MethodFn = for<'s, 'i> fn(
    &mut v8::PinScope<'s, 'i>,
    &FunctionCallbackArguments<'s>,
    &'static IfaceDesc,
    &'static MemberDesc,
    &mut ReturnValue<'s, v8::Value>,
);

/// Runtime dispatch handler for a single member on a prototype or constructor.
#[derive(Clone, Copy)]
pub enum MemberHandler {
    /// Custom Rust getter (read-only accessor).
    NativeGet(GetterFn),
    /// Custom Rust getter + setter (read-write accessor).
    NativeGetSet(GetterFn, SetterFn),
    /// Custom Rust prototype method.
    NativeMethod(MethodFn),
    /// Custom Rust static getter on constructor.
    StaticGet(GetterFn),
    /// Custom Rust static getter + setter on constructor.
    StaticGetSet(GetterFn, SetterFn),
    /// Custom Rust static method on constructor.
    StaticMethod(MethodFn),
    /// Declarative value-object slot accessor (reads/writes internal field `1 + slot_idx`).
    ValueSlot { slot_idx: u8, writable: bool },
    /// Declarative derived read-only accessor computed from root slots.
    DerivedSlot(fn(&[SlotVal]) -> SlotVal),
    /// Declarative `toJSON()` method iterating root's value/derived accessors in order.
    ToJson,
    /// Declarative static dictionary factory (e.g. `DOMRectReadOnly.fromRect`).
    StaticFactory {
        dict_name: &'static str,
        dict_slots: &'static [SlotDesc],
    },
    /// Constant integer property (installed with `attr_flags::CONST`).
    ConstI32(i32),
    /// Constant float property.
    ConstF64(f64),
    /// Constant string property.
    ConstStr(&'static str),
    /// Synchronous stub getter (brand-checked, returns `StubReturn`).
    StubGetter(StubReturn),
    /// Synchronous stub getter+setter (brand-checked, getter returns `StubReturn`, setter no-ops).
    StubGetSet(StubReturn),
    /// Synchronous stub method (brand-checked, returns `StubReturn`).
    StubSync(StubReturn),
    /// Promise-returning stub method (brand-checked, ALWAYS returns a native V8 Promise).
    StubPromise(StubReturn),
    /// Static synchronous stub getter on constructor.
    StaticStubGetter(StubReturn),
    /// Static synchronous stub method on constructor.
    StaticStubSync(StubReturn),
    /// Static Promise-returning stub method on constructor.
    StaticStubPromise(StubReturn),
    /// Alias sharing the exact same `v8::Function` object as `members[target_member_idx]`.
    Alias(u32),
}

/// One member declaration on a prototype or constructor.
#[derive(Clone, Copy)]
pub struct MemberDesc {
    /// Interface index within the same [`WebIdlRegistry::ifaces`] slice.
    pub iface_id: u16,
    pub key: MemberKey,
    pub attrs: u8,
    /// JS function `.length` for methods/static methods (ignored for accessors/consts).
    pub arity: u8,
    pub handler: MemberHandler,
}

/// One WebIDL interface declaration.
#[derive(Clone, Copy)]
pub struct IfaceDesc {
    pub name: &'static str,
    /// Unique DFS entry ID in the inheritance forest.
    /// An object with internal field 0 == `b` is an instance of `self` iff
    /// `b >= self.brand_id && b <= self.subtree_end` (O(1), unforgeable).
    pub brand_id: u16,
    /// Maximum `brand_id` in this interface's inheritance subtree (inclusive).
    pub subtree_end: u16,
    /// Parent interface index within the same [`WebIdlRegistry::ifaces`] slice.
    /// `ifaces` MUST be topologically ordered (`parent < self_idx`).
    pub parent: Option<u16>,
    pub ctor: CtorKind,
    /// Number of V8 internal fields (`>= 1`; slot 0 is always the brand Smi).
    pub internal_fields: u8,
    pub flags: IfaceFlags,
    /// Contiguous range `(start, len)` in [`WebIdlRegistry::members`] installed on
    /// `prototype` in exact Chrome 157 order.
    pub proto_members: (u32, u32),
    /// Contiguous range `(start, len)` in [`WebIdlRegistry::members`] installed on
    /// the constructor in exact Chrome 157 order.
    pub static_members: (u32, u32),
    /// Additional global constructor aliases sharing the exact same Function object
    /// (e.g. `WebKitCSSMatrix` -> `DOMMatrix`).
    pub aliases: &'static [&'static str],
}

/// Entry in `Window` global installation order.
#[derive(Clone, Copy, Debug)]
pub enum WindowEntry {
    /// Expose `ifaces[iface_id]` onto `globalThis`.
    Interface(u16),
    /// Expose `ifaces[iface_id]` under alias `name`.
    Alias { name: &'static str, iface_id: u16 },
}

/// A self-contained, process-static WebIDL table segment.
///
/// Built-in core interfaces (`diting_runtime`) and embedder interfaces
/// (`diting_js::webapi`) each provide a `&'static WebIdlRegistry` without
/// violating the crate dependency DAG.
pub struct WebIdlRegistry {
    pub ifaces: &'static [IfaceDesc],
    pub members: &'static [MemberDesc],
    pub window_order: &'static [WindowEntry],
}
