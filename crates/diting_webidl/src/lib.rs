//! # diting_webidl — Native Rust WebIDL bindings, DOM/CSSOM wrappers, and Web APIs
//!
//! Sits ABOVE `diting_runtime`, `diting_dom`, and `diting_css` (and BELOW
//! `diting_js`). Pure Rust + single V8 archive (zero BoringSSL / C / tokio /
//! `diting_net` / `diting_env` dependencies) so `diting_js/build.rs` can depend
//! on it safely in `[build-dependencies]` across all release targets.

pub(crate) mod arena;
pub mod document;
pub mod dom_core;
pub mod dom_direct;
pub mod dom_wrapper;
pub mod layout_host;
pub mod lock_manager;
pub mod media_probe;
pub(crate) mod native;
pub mod realm_state;
pub mod shared_worker_registry;
pub mod vm_bridge;
pub mod webapi;
pub mod webidl;
pub mod webmcp;
pub mod worker_bridge;
pub mod worker_wire;

pub use document::{
    ActiveScriptMeta, Document, NavActivation, RealmSharedHandles, ResourceTimingRecord,
    ScriptCtxRegistry,
};
pub use dom_core::DomCore;
pub use realm_state::{
    WebidlRealmState, attach_realm_state, set_disable_css_ref, set_document_ref, set_dom_core,
    set_dom_core_ref, set_dom_tree, set_dom_tree_ref, set_layout_host, set_realm_shared,
};
pub use vm_bridge::{SettleStateSnapshot, VmWebidlExt};
pub use webidl::core::v8_util::{PRIV_OPS, ops_obj};
pub use webidl::html::htmlelem_img_win::{PRIV_IMG_IN_ERR, PRIV_IMG_LAST_FAILED_URL};
pub use webidl::perf::perf_entries::{NavigationNetworkTiming, stamp_navigation_network_timing};
pub use webidl::perf::perf_rt::parse_server_timing_header;
pub use webidl::perf::screen_cdp::update_visual_viewport_pinch;
pub use webidl::security::{BlobCspSnapshot, lookup_blob_csp_snapshot, parse_reporting_endpoints};

/// Read a hidden `v8::Private` internal slot on `global` (invisible to JS,
/// snapshot-safe, replaces `globalThis.__diting_*` Rust-to-Rust globals).
#[inline]
pub fn global_priv_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'_, v8::Object>,
    key: &[u8],
) -> Option<v8::Local<'s, v8::Value>> {
    webidl::core::v8_util::priv_get(scope, global, key)
}

/// Write a hidden `v8::Private` internal slot on `global`.
#[inline]
pub fn global_priv_set(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    key: &[u8],
    val: v8::Local<'_, v8::Value>,
) {
    webidl::core::v8_util::priv_set(scope, global, key, val);
}

/// Call a function stored at hidden `v8::Private` internal slot `key` on `global`.
#[inline]
pub fn global_priv_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'_, v8::Object>,
    key: &[u8],
    args: &[v8::Local<'_, v8::Value>],
) -> Option<v8::Local<'s, v8::Value>> {
    webidl::core::v8_util::priv_call(scope, global, key, args)
}

/// Delete a hidden `v8::Private` internal slot `key` on `global`.
#[inline]
pub fn global_priv_delete(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    key: &[u8],
) {
    webidl::core::v8_util::priv_delete(scope, global, key);
}

/// Wrap any DOM node ID into its V8 wrapper value (or `null` if invalid/missing)
/// directly in Rust without going through `globalThis._wrap`.
#[inline]
pub fn wrap_nid_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'_, v8::Object>,
    nid: i32,
) -> v8::Local<'s, v8::Value> {
    webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, nid)
}

/// Number of internal patch-slot entries stored in the hidden `v8::Private`
/// `diting#g:patchSlots` array on `global`.
#[inline]
pub fn patch_slots_len(scope: &mut v8::PinScope<'_, '_>, global: v8::Local<'_, v8::Object>) -> u32 {
    webidl::finalize::finalize_window::patch_slots_len(scope, global)
}

/// Number of cached patch-slot entries in `DomWrapperTable::patch_slots`.
#[inline]
pub fn cached_patch_slots_len(scope: &v8::PinScope<'_, '_>) -> usize {
    dom_wrapper::cached_patch_slots_len(scope)
}

/// Immediately drain any pending V8 weak DOM-wrapper GC notifications and run
/// `DomTree::free_subtree` on unreferenced detached subtrees.
#[inline]
pub fn drain_pending_gc(scope: &v8::PinScope<'_, '_>) {
    let _ = dom_wrapper::drain_pending_gc(scope);
}

/// Return the number of `Strong` DOM wrapper roots currently stored in the
/// active realm's `DomWrapperTable` (used by lifecycle regression tests).
#[inline]
pub fn strong_wrapper_count(scope: &v8::PinScope<'_, '_>) -> usize {
    dom_wrapper::strong_wrapper_count(scope)
}

/// Drain pending async ResourceTiming records (ES module dependencies,
/// `<link rel="modulepreload">`) into the realm's `performance` buffer.
#[inline]
pub fn flush_pending_async_rt(scope: &mut v8::PinScope<'_, '_>) -> usize {
    webidl::perf::perf_api::flush_pending_async_rt(scope)
}

/// Prepare a parser-present or dynamically updated `<object>` / `<embed>` element
/// as a nested browsing context or subresource load.
#[inline]
pub fn maybe_prepare_object_or_embed(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    el: v8::Local<'_, v8::Value>,
) {
    webidl::dom::domhit_subres::maybe_prepare_object_or_embed(scope, global, el);
}

/// Wrap a DOM element node ID into its V8 `Object` wrapper directly in Rust
/// without going through `globalThis._wrapEl`.
#[inline]
pub fn wrap_elem_nid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'_, v8::Object>,
    nid: i32,
) -> Option<v8::Local<'s, v8::Object>> {
    webidl::dom::dom_wrap_sel::wrap_el_nid_fast(scope, global, nid)
}

/// Run `f` inside the real child `v8::Context` for an attached `<iframe>`
/// element identified by `nid` (with incumbent window scoped to the iframe for
/// the duration of `f` and restored immediately before return).
///
/// Returns `None` if `nid` is missing, detached, not an iframe, or its content
/// window/document cannot be materialized.
pub fn with_iframe_child_context<R>(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R,
) -> Option<R> {
    webidl::iframe::iframe_context::with_iframe_child_context(scope, nid, f)
}

/// Execute `f` inside `win`'s dedicated child iframe `v8::Context` (with
/// incumbent window and cross-origin guard armed). When `xo_only` is true,
/// enters the isolated child context only for cross-origin/sandboxed iframes,
/// returning `None` for same-origin iframes.
pub fn with_iframe_win_context<R>(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: v8::Local<'_, v8::Object>,
    win: v8::Local<'_, v8::Object>,
    xo_only: bool,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R,
) -> Option<R> {
    webidl::iframe::iframe_context::with_iframe_win_context(scope, top_global, win, xo_only, f)
}

/// True when `target` currently has at least one non-removed, non-internal
/// native `EventTarget` listener registered for `event_type` (e.g. `"click"`).
pub fn has_event_listener(
    scope: &mut v8::PinScope<'_, '_>,
    target: v8::Local<'_, v8::Object>,
    event_type: &str,
) -> bool {
    native::event_target_cdp::has_event_listener(scope, target, event_type)
}

fn collect_external_references() -> Vec<v8::ExternalReference> {
    let mut v = Vec::new();
    v.extend(native::external_refs());
    v.extend(webidl::external_refs());
    v
}

/// Read the hidden `v8::Private` `_iframeDoc` handle on an `HTMLIFrameElement`.
pub fn get_iframe_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    iframe_el: v8::Local<'_, v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    webidl::core::v8_util::priv_get_obj(scope, iframe_el, b"diting#iframeDoc")
}

/// Read the hidden `v8::Private` `_iframeWin` handle on an `HTMLIFrameElement`.
pub fn get_iframe_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    iframe_el: v8::Local<'_, v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    webidl::core::v8_util::priv_get_obj(scope, iframe_el, b"diting#iframeWin")
}

/// Read the hidden `v8::Private` `_iframeEl` owner element on an `_IframeDocument`.
pub fn get_iframe_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    iframe_doc: v8::Local<'_, v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    webidl::core::v8_util::priv_get_obj(scope, iframe_doc, b"diting#iframeEl")
}

/// Re-prototype a freshly constructed host WebIDL object onto an iframe
/// window's realm-local mirror of its prototype so `instanceof` checks inside
/// the iframe observe the iframe's own interface prototypes.
#[inline]
pub fn reproto_host_obj_to_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: v8::Local<'_, v8::Object>,
    win: v8::Local<'_, v8::Object>,
    obj: v8::Local<'_, v8::Object>,
) {
    webidl::iframe::iframe_proto::reproto_host_obj_to_iframe(scope, top_global, win, obj);
}

/// Align an iframe-dispatched `Event`'s `timeStamp` to the iframe's own
/// `performance.timeOrigin` and re-prototype any nested `TouchList` objects.
#[inline]
pub fn sync_iframe_event_timestamp(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: v8::Local<'_, v8::Object>,
    win: v8::Local<'_, v8::Object>,
    ev: v8::Local<'_, v8::Object>,
) {
    webidl::iframe::iframe_xo_globals::sync_iframe_event_timestamp(scope, top_global, win, ev);
}

pub use webidl::dom::domsmall_api::parse_xml_stylesheet_pseudo_attrs;
pub use webidl::html::script_prep::{
    flush_written_defer_scripts, has_pending_written_defer_scripts,
};
pub use webidl::iframe::iframe_runner::parse_meta_refresh_seconds;
pub use webidl::perf::perf_rt::tao_header_allows;

/// Register `diting_webidl`'s snapshot external references and runtime hooks
/// (native Segment-0 faces, Trusted Types / CSP codegen gates, worker module
/// interceptors) into `diting_runtime`.
///
/// Idempotent — must be called once per process before baking or restoring any
/// WebIDL-enabled V8 snapshot.
fn try_child_dynamic_import<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_defined_options: v8::Local<'s, v8::Data>,
    resource_name: v8::Local<'s, v8::Value>,
    specifier: v8::Local<'s, v8::String>,
    import_attributes: v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>> {
    webidl::worker::service_worker_boot::try_sw_dynamic_import(scope)
        .or_else(|| {
            webidl::worker::worker_module_v8::try_worker_dynamic_import(
                scope,
                host_defined_options,
                resource_name,
                specifier,
                import_attributes,
            )
        })
        .or_else(|| {
            webidl::iframe::iframe_module::try_iframe_dynamic_import(
                scope,
                host_defined_options,
                resource_name,
                specifier,
                import_attributes,
            )
        })
}

fn try_init_child_import_meta(
    scope: &mut v8::PinCallbackScope<'_, '_>,
    context: v8::Local<'_, v8::Context>,
    module: v8::Local<'_, v8::Module>,
    meta: v8::Local<'_, v8::Object>,
) -> bool {
    webidl::worker::worker_module_v8::try_init_worker_import_meta(scope, context, module, meta)
        || webidl::iframe::iframe_module::try_init_iframe_import_meta(scope, context, module, meta)
}

pub fn record_main_doc_avail_image(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    resolved_url: &str,
    cors_key: &str,
    dims: Option<(f64, f64)>,
) {
    let dk = v8::String::new(scope, "document").unwrap();
    if let Some(doc) = global
        .get(scope, dk.into())
        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
    {
        webidl::html::htmlelem_img_win::record_doc_avail_image(
            scope,
            doc,
            resolved_url,
            cors_key,
            dims,
        );
    }
}

pub fn pick_img_source_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    img: v8::Local<'_, v8::Object>,
) -> Option<String> {
    webidl::html::htmlelem_img_srcset::pick_img_source_url_dom(scope, global, img)
}

pub fn set_img_current_src(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    img: v8::Local<'_, v8::Object>,
    resolved_url: &str,
) {
    webidl::html::htmlelem_img_srcset::set_img_current_src(scope, global, img, resolved_url);
}

pub fn boot_doc_css_resources(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    doc: v8::Local<'_, v8::Object>,
) {
    let _ = webidl::dom::domhit_subres::boot_doc_css_resources(scope, global, doc, None);
}

pub fn init_runtime() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        diting_runtime::snapshot::register_external_references(collect_external_references);
        diting_runtime::register_runtime_hooks(diting_runtime::RuntimeHooks {
            install_native_faces: Some(native::install),
            evaluate_codegen_from_strings: Some(
                webidl::security::trusted_types::evaluate_codegen_from_strings,
            ),
            evaluate_wasm_codegen: Some(webidl::security::trusted_types::evaluate_wasm_codegen),
            try_worker_dynamic_import: Some(try_child_dynamic_import),
            check_worker_csp: Some(webidl::worker::worker_csp::check_worker_csp_rust),
            try_init_worker_import_meta: Some(try_init_child_import_meta),
        });
    });
}
