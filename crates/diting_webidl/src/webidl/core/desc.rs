//! V8-bound WebIDL descriptor types over engine-agnostic
//! [`diting_webidl_tables::desc`].
//!
//! Pure-data descriptors and all four Chrome 157 static truth tables live in
//! the zero-dependency `diting_webidl_tables` crate; this module adds the four
//! V8 callback function-pointer types (`CtorFn`, `GetterFn`, `SetterFn`,
//! `MethodFn`) and zero-cost `from_table` lifting from `Table*` descriptors.

use v8::{FunctionCallbackArguments, Local, ReturnValue};

pub use diting_webidl_tables::desc::{
    IfaceFlags, MemberKey, SlotDefault, SlotDesc, SlotVal, StubReturn, TableIfaceDesc,
    TableMemberDesc, TableWebIdlRegistry, WellKnownSymbol, WindowEntry, attr_flags,
};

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

/// A self-contained, process-static V8-bound WebIDL table segment.
pub struct WebIdlRegistry {
    pub ifaces: &'static [IfaceDesc],
    pub members: &'static [MemberDesc],
    pub window_order: &'static [WindowEntry],
}

impl IfaceDesc {
    /// Lift an engine-agnostic [`TableIfaceDesc`] from `diting_webidl_tables`
    /// into a V8-bound [`IfaceDesc`].
    #[inline]
    pub const fn from_table(t: &TableIfaceDesc) -> Self {
        let ctor = match t.ctor {
            diting_webidl_tables::CtorKind::Illegal
            | diting_webidl_tables::CtorKind::Custom { .. } => CtorKind::Illegal,
            diting_webidl_tables::CtorKind::ValueSlots { arity, slots } => {
                CtorKind::ValueSlots { arity, slots }
            }
        };
        Self {
            name: t.name,
            brand_id: t.brand_id,
            subtree_end: t.subtree_end,
            parent: t.parent,
            ctor,
            internal_fields: t.internal_fields,
            flags: t.flags,
            proto_members: t.proto_members,
            static_members: t.static_members,
            aliases: t.aliases,
        }
    }
}

impl MemberDesc {
    /// Lift an engine-agnostic [`TableMemberDesc`] from `diting_webidl_tables`
    /// into a V8-bound [`MemberDesc`].
    #[inline]
    pub const fn from_table(t: &TableMemberDesc) -> Self {
        use diting_webidl_tables::MemberHandler as TH;
        let handler = match t.handler {
            TH::ValueSlot { slot_idx, writable } => MemberHandler::ValueSlot { slot_idx, writable },
            TH::DerivedSlot(f) => MemberHandler::DerivedSlot(f),
            TH::ToJson => MemberHandler::ToJson,
            TH::StaticFactory {
                dict_name,
                dict_slots,
            } => MemberHandler::StaticFactory {
                dict_name,
                dict_slots,
            },
            TH::ConstI32(v) => MemberHandler::ConstI32(v),
            TH::ConstF64(v) => MemberHandler::ConstF64(v),
            TH::ConstStr(v) => MemberHandler::ConstStr(v),
            TH::StubGetter(r) => MemberHandler::StubGetter(r),
            TH::StubGetSet(r) => MemberHandler::StubGetSet(r),
            TH::StubSync(r) => MemberHandler::StubSync(r),
            TH::StubPromise(r) => MemberHandler::StubPromise(r),
            TH::StaticStubGetter(r) => MemberHandler::StaticStubGetter(r),
            TH::StaticStubSync(r) => MemberHandler::StaticStubSync(r),
            TH::StaticStubPromise(r) => MemberHandler::StaticStubPromise(r),
            TH::Alias(idx) => MemberHandler::Alias(idx),
            TH::NativeGet(_)
            | TH::NativeGetSet(_, _)
            | TH::NativeMethod(_)
            | TH::StaticGet(_)
            | TH::StaticGetSet(_, _)
            | TH::StaticMethod(_) => MemberHandler::StubSync(StubReturn::Undefined),
        };
        Self {
            iface_id: t.iface_id,
            key: t.key,
            attrs: t.attrs,
            arity: t.arity,
            handler,
        }
    }
}
