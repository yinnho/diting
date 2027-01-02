pub mod async_glue;
pub mod engine;
mod layout_policy;
pub mod module_loader;
pub mod ops;
pub mod runtime;
pub mod security;
pub mod sse;
pub mod webapi;
pub(crate) mod worker_fetch;
pub(crate) mod worker_shared;
pub(crate) mod worker_telemetry;
pub(crate) mod worker_thread;
pub mod ws;
pub mod xpath_eval;

pub use diting_css::{CssMediaType, MediaOverrides, media_query_applies_with};
pub use diting_runtime::audio_ring;
pub use diting_runtime::inspector::{InspectorCommand, NotificationSink};
pub use diting_runtime::modules::ScriptHostOptions;
pub use diting_runtime::vm::LifecycleTarget;
pub use diting_runtime::{ModuleId, whatwg_url_origin, whatwg_url_origin_str};
pub use diting_webidl::worker_bridge::SharedOriginContext;
pub use diting_webidl::{
    BlobCspSnapshot, Document, NavActivation, NavigationNetworkTiming, lookup_blob_csp_snapshot,
    parse_meta_refresh_seconds, tao_header_allows,
};
pub use engine::{
    EngineCapabilities, EngineKind, TerminationHandle, active_engine, engine_capabilities,
    js_engine_name, js_engine_version,
};
pub use import_map::ImportMap;
pub use layout_policy::LayoutPolicy;
pub use ops::ed25519::verify_ed25519;
pub use ops::{BgNetStats, LiveFetchStreamInfo, bg_net_stats};
pub use runtime::{
    MarkdownStyle, NativeDragKind, NativeInputOp, NativeKeyEvent, NativeKeyKind, NativeMouseEvent,
    NativeMouseKind, NativeTouchKind, NativeTouchPoint, SharedIsolateScope, VisibleIframe,
    cancel_current_shared_isolate_termination, dom_key_code, enter_shared_isolate_scope,
};
pub use worker_thread::{set_worker_cpu_profiler_active, stop_and_harvest_worker_cpu_profiles};

pub(crate) mod cdp_log;
pub(crate) mod font_metrics;
mod font_metrics_cache;
mod font_metrics_consts;
pub(crate) mod font_tables;
mod import_map;
pub(crate) mod storage_disk;
mod write_stream;

/// The active JS engine version the kernel actually executes scripts on (#102)
/// — the engine truth behind the UA string a site sees. Safe to call before any
/// isolate exists (a static string in the binary).
pub fn v8_version() -> &'static str {
    engine::js_engine_version()
}

static THREAD_RELEASE_HOOK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Register a process-level allocator reclamation callback (for example
/// `release_mem::release_to_os` in `diting-browser`) invoked when short-lived
/// engine worker threads tear down after clearing thread-local caches.
pub fn register_thread_release_hook(hook: fn()) {
    let _ = THREAD_RELEASE_HOOK.set(hook);
}

/// Invoke the registered allocator reclamation hook (if any), e.g. mimalloc
/// `mi_collect(true)` after GC frees detached DOM subtrees.
pub(crate) fn invoke_thread_release_hook() {
    if let Some(hook) = THREAD_RELEASE_HOOK.get() {
        hook();
    }
}

/// Clear thread-local engine caches owned by `diting_js` (e.g. per-sheet CSS
/// parse cache) on the calling thread.
pub fn clear_thread_caches() {
    #[cfg(feature = "screenshot")]
    ops::clear_thread_sheet_piece_cache();
}

/// Clear thread-local engine caches on an exiting worker thread and invoke the
/// registered allocator reclamation hook (if any) so abandoned thread heaps
/// purge promptly back to the OS.
pub(crate) fn cleanup_worker_thread_exit() {
    diting_dom::selector::clear_thread_selector_cache();
    diting_css::props::clear_js();
    diting_css::clear_thread_layer_table();
    #[cfg(feature = "screenshot")]
    diting_layout::clear_thread_text_caches();
    clear_thread_caches();
    if let Some(hook) = THREAD_RELEASE_HOOK.get() {
        hook();
    }
}

/// Flush dirty persistent web storage to disk and drop process-global idle
/// caches (decompressed font-metrics blocks, parsed metrics tables, pooled
/// fetch clients, inherited local-worker CSP snapshots, and clean disk-backed
/// storage mirrors) when no active sessions remain. All cleared caches
/// repopulate lazily on next use.
pub fn flush_idle_global_caches() {
    font_tables::clear_decoded_cache();
    font_metrics_cache::clear_metrics_cache();
    ops::flush_and_evict_idle_storage();
    diting_webidl::webidl::clear_inherited_local_worker_csp();
    diting_runtime::clear_code_cache();
}

/// Serializes this crate's tests that read or mutate
/// `DITING_ALLOW_PRIVATE_NETWORK` — process env is shared across parallel
/// test threads. Each engine crate's test binary is its own process since
/// #58, so each carries its own lock (diting_net's is test-only and
/// invisible here).
#[cfg(test)]
pub(crate) static PRIVATE_NET_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
