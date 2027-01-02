//! Pure-data Chrome 157 surface-finalization and global-surface descriptor
//! types shared across JS engine backends.

use crate::desc::WellKnownSymbol;

#[derive(Clone, Copy)]
pub struct PropListSpec {
    pub iface: &'static str,
    pub props: &'static [&'static str],
}

#[derive(Clone, Copy)]
pub enum SymAddVal {
    Str(&'static str),
    ArrayValues,
    ProtoMethod(&'static str),
    Unscopables(&'static [&'static str]),
}

#[derive(Clone, Copy)]
pub struct SymAddSpec {
    pub sym: WellKnownSymbol,
    pub val: SymAddVal,
    pub flags: u8,
}

#[derive(Clone, Copy)]
pub struct SymIfaceSpec {
    pub name: &'static str,
    pub remove_to_string_tag: bool,
    pub add: &'static [SymAddSpec],
    pub order: &'static [WellKnownSymbol],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    Acc,
    Fn,
    Number,
    String,
}

#[derive(Clone, Copy)]
pub struct ShapeMemberSpec {
    pub name: &'static str,
    pub kind: ShapeKind,
    /// Expected `fn.length` when `kind == ShapeKind::Fn`, else `-1`.
    pub arity: i16,
    /// Bitmask of `attr_flags` (`DONT_ENUM`, `DONT_DELETE`, `READ_ONLY`).
    pub flags: u8,
}

#[derive(Clone, Copy)]
pub struct ShapeIfaceSpec {
    pub name: &'static str,
    pub ctor_len: i16,
    pub proto_order: &'static [&'static str],
    pub static_order: &'static [&'static str],
    pub proto_members: &'static [ShapeMemberSpec],
    pub static_members: &'static [ShapeMemberSpec],
}

pub struct SurfaceFinalize {
    pub syms: &'static [SymIfaceSpec],
    pub shapes: &'static [ShapeIfaceSpec],
    pub window_order: &'static [&'static str],
    pub internal_names: &'static [&'static str],
    pub hide_priv: &'static [PropListSpec],
    pub lift_rw: &'static [PropListSpec],
    pub lift_ro: &'static [PropListSpec],
}

#[derive(Clone, Copy)]
pub struct ThrowCtorSpec {
    pub name: &'static str,
    pub len: u8,
    pub msg: &'static str,
}

#[derive(Clone, Copy)]
pub struct NamedLenSpec {
    pub name: &'static str,
    pub len: u8,
}

pub struct GlobalSurfaceSpec {
    pub throw_ctors: &'static [ThrowCtorSpec],
    pub ok_ctors: &'static [NamedLenSpec],
    pub methods: &'static [NamedLenSpec],
    pub const_tables: &'static [&'static str],
    pub obj_getters: &'static [(&'static str, &'static str)],
    pub et_chain: &'static [(&'static str, &'static str)],
    pub audit_chain: &'static [(&'static str, &'static str)],
    pub et_alias: &'static [(&'static str, &'static str)],
    pub et_singleton: &'static [(&'static str, &'static str)],
}
