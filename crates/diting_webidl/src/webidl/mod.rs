//! Generic native WebIDL binding kernel and domain-organized Chrome 157 bindings.
//!
//! Organized into 18 domain modules (`core`, `dom`, `html`, `cssom`, `anim`,
//! `canvas`, `svg`, `fetch`, `streams`, `storage`, `worker`, `iframe`,
//! `crypto`, `security`, `media`, `perf`, `window`, `finalize`) plus ordered
//! snapshot installation [`stages`].

pub(crate) mod anim;
pub(crate) mod canvas;
pub(crate) mod core;
pub(crate) mod crypto;
pub(crate) mod cssom;
pub(crate) mod dom;
pub(crate) mod fetch;
pub(crate) mod finalize;
pub(crate) mod html;
pub(crate) mod iframe;
pub(crate) mod media;
pub(crate) mod perf;
pub(crate) mod security;
pub mod stages;
pub(crate) mod storage;
pub(crate) mod streams;
pub(crate) mod svg;
pub(crate) mod window;
pub(crate) mod worker;

use diting_runtime::state::OpState;
use std::cell::RefCell;
use std::rc::Rc;

/// Public WebIDL conversion helpers (tested directly by `tests/webidl_kernel.rs`).
pub mod convert {
    pub use super::core::convert::*;
}

// Public types needed by generated `webapi/*_gen.rs` tables and `diting_js`
pub use canvas::canvas2d_gpu::{Canvas2dGpuOp, CanvasGpuHost, register_canvas_gpu_host};
pub use canvas::canvas2d_text::{
    FontMeasureOut, FontMeasureReq, FontMetricsHost, register_font_metrics_host,
};
pub use canvas::webgl_gpu::{
    WebGlActiveInfo, WebGlAttribState, WebGlDrawState, WebGlGpuCmd, WebGlGpuHost, WebGlLinkResult,
    WebGlUniformValue, WebGlUnpackParams, register_webgl_gpu_host,
};
pub use core::desc::{
    CtorFn, CtorKind, GetterFn, IfaceDesc, IfaceFlags, MemberDesc, MemberHandler, MemberKey,
    MethodFn, SetterFn, SlotDefault, SlotDesc, SlotVal, StubReturn, WebIdlRegistry,
    WellKnownSymbol, WindowEntry, attr_flags,
};
pub use core::dispatch::{external_refs, is_brand, is_iface_instance, read_handle, write_handle};
pub use core::install::{install_all, install_segment, patch_missing_segment};
pub use core::registry::{SEG_BUILTIN, SEG_EMBEDDER, SegmentReg, register_segment};
pub use cssom::computed_style::cs_cache_has_elem_nid;
pub use cssom::css_rules_parse::split_css_decls;
pub use cssom::cssom_sheets::clear_cascade_cache;
pub use dom::inner_text::{
    collapse_html_spaces, collapse_inline_spaces_only, is_block_tag, is_pre_tag, is_skip_tag,
    it_apply_transform, it_normalize_newlines,
};
pub use finalize::finalize_core::{
    ShapeIfaceSpec, ShapeKind, ShapeMemberSpec, SurfaceFinalize, SymAddSpec, SymAddVal,
    SymIfaceSpec,
};
pub use finalize::finalize_patches::PropListSpec;
pub use finalize::finalize_surface::{GlobalSurfaceSpec, NamedLenSpec, ThrowCtorSpec};
pub use html::reflect::{
    ConstGetterVal, ReflectEntry, ReflectIfacePlan, ReflectKind, ReflectSpec, WrapConv,
};
pub use html::script_prep::decode_data_text_url_rust;
pub use security::csp_report::install_wasm_compile_streaming;
pub use security::fingerprint_init::run_diting_init;
pub use stages::{
    apply_final_chrome_shape, apply_interface_sweep_stage, apply_prototype_ladders_and_mixins,
    apply_surface_stage, install_canvas_and_media_early, install_core_bootstrap,
    install_crypto_net_perf, install_cssom_and_elements, install_cssom_svg_gaps, install_dom_core,
    install_dom_html_apis, install_fetch_and_forms_early, install_html_core,
    install_persona_and_timers, install_streams_and_async, install_tail_and_security,
    install_workers_iframes_storage,
};
pub use window::extras_api::{
    CanvasBlankConst, ExtrasHost, SvgFilterIfaceSpec, SvgFilterKind, SvgFilterMember,
    WebGlExtMember, WebGlExtSpec,
};
pub use worker::worker_csp::clear_inherited_local_worker_csp;
pub mod worker_runtime {
    pub use super::worker::worker_isolate_shared::dispatch_shared_worker_connect_port;
    pub use super::worker::worker_threaded::{
        SyncImportFetcher, WorkerGlobalInit, close_dedicated_worker_scope_ports_and_children,
        dispatch_dedicated_worker_inbound_message, dress_dedicated_worker_global_scope,
        eval_dedicated_classic_top_level, flush_worker_csp_violations, poll_realm_worker_bridges,
        report_dedicated_worker_exception, start_dedicated_worker_cdp_eval,
    };
}

/// Isolate slot holding the shared [`OpState`] cell installed by [`crate::Vm`].
pub(crate) type OpStateSlot = Rc<RefCell<OpState>>;

/// Borrow the active realm's [`OpState`] from inside any native WebIDL callback.
///
/// Resolves from the active `RealmSlots` installed on the isolate when a `Vm`
/// context is entered, falling back to the legacy `OpStateSlot` if present.
/// Returns `None` if no `OpState` was installed on this context (e.g. during
/// snapshot bake or in a bare `Vm::new()` without ops).
pub fn with_op_state<R>(
    scope: &v8::Isolate,
    f: impl FnOnce(&Rc<RefCell<OpState>>) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) =
        diting_runtime::vm::with_op_state(scope, |slot| (f_opt.take().unwrap())(slot))
    {
        return Some(res);
    }
    let slot = scope.get_slot::<OpStateSlot>().cloned()?;
    Some((f_opt.take().unwrap())(&slot))
}

/// Borrow the current context's [`OpState`] from an entered `PinScope`.
///
/// Checks fast TLS first (when inside `ActiveRealmGuard`), then falls back to
/// `Context::get_slot::<RealmSlots>()` so callbacks invoked during isolate-wide
/// foreground task drains still resolve their own context's `OpState`.
pub fn with_op_state_from_scope<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&Rc<RefCell<OpState>>) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) =
        diting_runtime::vm::with_op_state_from_scope(scope, |slot| (f_opt.take().unwrap())(slot))
    {
        return Some(res);
    }
    let slot = scope.get_slot::<OpStateSlot>().cloned()?;
    Some((f_opt.take().unwrap())(&slot))
}
