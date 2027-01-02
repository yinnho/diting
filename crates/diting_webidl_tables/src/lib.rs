//! # diting_webidl_tables — V8-free Chrome 157 static WebIDL truth tables
//!
//! Pure-Rust, zero-dependency `.rodata` tables generated directly from Chrome
//! 157 ground truth (`tools/webplatform/gen/gen_webidl_rust.py`, freshness-gated
//! byte-for-byte by `tools/webplatform/check_fresh.sh`).
//!
//! Consumed by both the V8 binding kernel (`diting_webidl`) and the Yinglong
//! binding kernel (`diting_webidl_yl`) without pulling in any JS engine crate.

pub mod desc;
pub mod extras;
pub mod finalize;
pub mod reflect;

pub mod extras_gen;
pub mod finalize_gen;
pub mod reflect_gen;
pub mod tables_gen;

pub use desc::{
    CtorKind, IfaceDesc, IfaceFlags, MemberDesc, MemberHandler, MemberKey, SlotDefault, SlotDesc,
    SlotVal, StubReturn, TableCtorKind, TableIfaceDesc, TableMemberDesc, TableMemberHandler,
    TableWebIdlRegistry, WebIdlRegistry, WellKnownSymbol, WindowEntry, attr_flags,
};
pub use extras::{
    CanvasBlankConst, ExtrasHost, SvgFilterIfaceSpec, SvgFilterKind, SvgFilterMember,
    WebGlExtMember, WebGlExtSpec,
};
pub use finalize::{
    GlobalSurfaceSpec, NamedLenSpec, PropListSpec, ShapeIfaceSpec, ShapeKind, ShapeMemberSpec,
    SurfaceFinalize, SymAddSpec, SymAddVal, SymIfaceSpec, ThrowCtorSpec,
};
pub use reflect::{
    ConstGetterVal, ReflectEntry, ReflectIfacePlan, ReflectKind, ReflectSpec, WrapConv,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_truth_tables_are_populated_and_v8_free() {
        assert!(
            tables_gen::REGISTRY.ifaces.len() >= 480,
            "expected >= 480 Chrome WebIDL interfaces, got {}",
            tables_gen::REGISTRY.ifaces.len()
        );
        assert!(
            tables_gen::REGISTRY.members.len() >= 2500,
            "expected >= 2500 Chrome WebIDL members, got {}",
            tables_gen::REGISTRY.members.len()
        );
        assert!(finalize_gen::FINALIZE.shapes.len() >= 900);
        assert!(finalize_gen::FINALIZE.syms.len() >= 900);
        assert!(!finalize_gen::WINDOW_ORDER.is_empty());
        assert!(!finalize_gen::SURFACE.throw_ctors.is_empty());
        assert!(!reflect_gen::SPECS.is_empty());
        assert!(!reflect_gen::PLAN.is_empty());
        assert!(!extras_gen::EXTRAS_HOST.canvas_blanks.is_empty());
        assert!(!extras_gen::EXTRAS_HOST.webgl_exts.is_empty());
        assert!(!extras_gen::EXTRAS_HOST.svg_filters.is_empty());
    }
}
