pub mod async_glue;
mod layout_policy;
pub mod module_loader;
pub mod ops;
pub mod runtime;
pub mod security;
pub mod sse;
pub mod webapi;
pub(crate) mod worker_fetch;
pub(crate) mod worker_telemetry;
pub(crate) mod worker_thread;
pub mod ws;
pub mod xpath_eval;

pub use diting_css::{media_query_applies_with, CssMediaType, MediaOverrides};
pub use diting_runtime::inspector::{InspectorCommand, NotificationSink};
pub use diting_runtime::vm::LifecycleTarget;
pub use diting_runtime::ModuleId;
pub use diting_webidl::{Document, NavActivation};
pub use import_map::ImportMap;
pub use layout_policy::LayoutPolicy;
pub use ops::ed25519::verify_ed25519;
pub use runtime::{
    cancel_current_shared_isolate_termination, enter_shared_isolate_scope, MarkdownStyle,
    NativeMouseEvent, NativeMouseKind, SharedIsolateScope,
};
pub use worker_thread::{set_worker_cpu_profiler_active, stop_and_harvest_worker_cpu_profiles};

/// The snapshot's script sources as process-static UTF-16 buffers —
/// same generated file the build script baked with (#276 memory
/// campaign). Registered with diting_runtime before the first realm so
/// restore-side external strings resolve by index into OUR .rodata.
pub mod snapshot_sources {
    include!(concat!(env!("OUT_DIR"), "/snapshot_sources_ascii.rs"));
}
pub(crate) mod cdp_log;
pub(crate) mod font_metrics;
mod font_metrics_cache;
mod font_metrics_consts;
pub(crate) mod font_tables;
mod import_map;
pub(crate) mod storage_disk;
mod write_stream;

/// The V8 version the kernel actually executes scripts on (#102) — the
/// engine truth behind the UA string a site sees. Safe to call before any
/// isolate exists (a static string in the binary).
pub fn v8_version() -> &'static str {
    v8::V8::get_version()
}

static THREAD_RELEASE_HOOK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Register a process-level allocator reclamation callback (for example
/// `release_mem::release_to_os` in `diting-browser`) invoked when short-lived
/// engine worker threads tear down after clearing thread-local caches.
pub fn register_thread_release_hook(hook: fn()) {
    let _ = THREAD_RELEASE_HOOK.set(hook);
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
    ops::clear_fetch_client_cache();
    ops::flush_and_evict_idle_storage();
    diting_webidl::webidl::clear_inherited_local_worker_csp();
    diting_runtime::clear_code_cache();
}

/// Drop pooled JS fetch clients bound to `runtime_id` before that runtime exits.
pub fn flush_runtime_caches(runtime_id: tokio::runtime::Id) {
    ops::clear_runtime_fetch_client_cache(runtime_id);
}

/// Serializes this crate's tests that read or mutate
/// `DITING_ALLOW_PRIVATE_NETWORK` — process env is shared across parallel
/// test threads. Each engine crate's test binary is its own process since
/// #58, so each carries its own lock (diting_net's is test-only and
/// invisible here).
#[cfg(test)]
pub(crate) static PRIVATE_NET_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
