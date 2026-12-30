//! Native (Rust-backed) Web IDL interfaces.
//!
//! `DOMRect*`, `DOMPoint*`, and `DOMException` now run directly on the generic
//! [`crate::webidl`] binding kernel via [`builtin_registry::REGISTRY`]
//! (Segment 0). Remaining hand-wired native modules (`matrix`, `quad`,
//! `event`, `event_target`, `reflect`, `urlpattern`) stay here temporarily
//! until migrated into `diting_js::webapi` in Phase B/C.

pub(crate) mod builtin_registry;
pub(crate) mod convert;
pub(crate) mod event;
pub(crate) mod event_target;
pub(crate) mod event_target_cdp;
mod event_target_dispatch;
mod event_target_dispatch_helpers;
mod event_target_shadow;
pub(crate) mod matmath;
pub(crate) mod matrix;
mod matrix_conv;
pub(crate) mod quad;
pub(crate) mod urlpattern;

/// Native callbacks that must be registered as external references.
/// Append-only: V8 stores snapshotted callbacks by INDEX into the combined
/// table, so the order below is load-bearing.
pub(crate) fn external_refs() -> Vec<v8::ExternalReference> {
    let mut v = event_target::external_refs();
    v.extend(event::external_refs());
    v.extend(matrix::external_refs());
    v.extend(quad::external_refs());
    v.extend(urlpattern::external_refs());
    v
}

/// Install every native interface onto the context's global. Runs inside
/// `install_faces`, so the bake and a fresh VM see the identical object.
pub(crate) fn install(scope: &mut v8::PinScope<'_, '_>, global: v8::Local<v8::Object>) {
    crate::webidl::register_segment(crate::webidl::SEG_BUILTIN, &builtin_registry::REGISTRY);
    crate::webidl::register_segment(
        crate::webidl::SEG_EMBEDDER,
        &crate::webapi::tables_gen::REGISTRY,
    );
    crate::webidl::install_all(scope, global);
    matrix::install(scope, global);
    quad::install(scope, global);
    event::install(scope, global);
    event_target::capture_dom_exception(scope, global);
    event_target::install(scope, global);
    urlpattern::install(scope, global);
}
