pub mod async_glue;
mod document;
mod layout_policy;
pub mod module_loader;
pub mod ops;
pub mod runtime;
pub mod security;
pub mod sse;
pub mod webapi;
pub(crate) mod worker_fetch;
pub(crate) mod worker_thread;
pub mod ws;
pub mod xpath_eval;

pub use diting_css::{media_query_applies_with, CssMediaType, MediaOverrides};
pub use diting_runtime::inspector::{InspectorCommand, NotificationSink};
pub use diting_runtime::ModuleId;
pub use document::Document;
pub use import_map::ImportMap;
pub use layout_policy::LayoutPolicy;
pub use runtime::{
    cancel_current_shared_isolate_termination, enter_shared_isolate_scope, MarkdownStyle,
    SharedIsolateScope,
};
pub use worker_thread::{set_worker_cpu_profiler_active, stop_and_harvest_worker_cpu_profiles};

/// The snapshot's script sources as process-static UTF-16 buffers —
/// same generated file the build script baked with (#276 memory
/// campaign). Registered with diting_runtime before the first realm so
/// restore-side external strings resolve by index into OUR .rodata.
pub mod snapshot_sources {
    include!(concat!(env!("OUT_DIR"), "/snapshot_sources_ascii.rs"));
}
pub(crate) mod font_metrics;
mod font_metrics_cache;
mod font_metrics_consts;
pub(crate) mod font_tables;
mod import_map;
mod write_stream;

/// The V8 version the kernel actually executes scripts on (#102) — the
/// engine truth behind the UA string a site sees. Safe to call before any
/// isolate exists (a static string in the binary).
pub fn v8_version() -> &'static str {
    v8::V8::get_version()
}

/// Flush dirty persistent web storage to disk and drop process-global idle
/// caches (decompressed font-metrics blocks, parsed metrics tables, pooled
/// fetch clients, and clean disk-backed storage mirrors) when no active
/// sessions remain. All cleared caches repopulate lazily on next use.
pub fn flush_idle_global_caches() {
    font_tables::clear_decoded_cache();
    font_metrics_cache::clear_metrics_cache();
    ops::clear_fetch_client_cache();
    ops::flush_and_evict_idle_storage();
}

/// Serializes this crate's tests that read or mutate
/// `DITING_ALLOW_PRIVATE_NETWORK` — process env is shared across parallel
/// test threads. Each engine crate's test binary is its own process since
/// #58, so each carries its own lock (diting_net's is test-only and
/// invisible here).
#[cfg(test)]
pub(crate) static PRIVATE_NET_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
