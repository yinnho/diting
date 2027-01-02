//! Diting (谛听) — the browser engine under Diting.
//!
//! One responsibility: load and run a page — network → DOM → CSS → layout →
//! paint, with a built-in V8 runtime. No product concerns live here
//! (ARCHITECTURE.md §2, rule R2). The facade exposes the Page/runtime API plus
//! the acquisition/render primitives the product legitimately consumes; the
//! remaining internal surface is tolerated legacy surface (§3), not a claim
//! that every consumer is Page-only.
//!
//! Facade since #58: the engine lives in the `diting_*` crates (env → dom →
//! css → layout; net; js; page) and this crate re-exports them under their
//! old module paths, so `diting::diting_dom::…` and friends keep working.

pub use diting_css;
pub use diting_dom;
pub use diting_dom::data_url::{percent_decode_bytes, percent_decode_utf8};
pub use diting_env::{
    atomic_fs, chrome_target, env_knobs, http_date, locale, mime, proxy_rules, route_table, routing,
};
#[cfg(feature = "gpu")]
pub use diting_gpu;
pub use diting_js;
pub use diting_js::{
    EngineCapabilities, EngineKind, SharedIsolateScope, SharedOriginContext, TerminationHandle,
    active_engine, engine_capabilities, js_engine_name, js_engine_version, whatwg_url_origin,
    whatwg_url_origin_str,
};
#[cfg(feature = "screenshot")]
pub use diting_layout;
pub use diting_net;
pub use diting_page as diting_browser;
// Bundled CJK font supply for /screenshot determinism (batch 3c) — lives
// inside diting_layout (fonts and layout reference each other).
#[cfg(feature = "screenshot")]
pub use diting_layout::diting_fonts;

/// Construct a thread-scoped [`SharedIsolateScope`] backed by one snapshot-
/// restored V8 Isolate so multiple [`diting_js::runtime::JsRuntime`] contexts on
/// the same thread share one Isolate cleanly.
pub fn enter_shared_isolate_scope() -> Result<SharedIsolateScope, String> {
    diting_js::enter_shared_isolate_scope()
}

/// Clear any pending isolate-wide V8 termination on the calling thread's
/// active [`SharedIsolateScope`] between cooperative session turns.
pub fn cancel_current_shared_isolate_termination() {
    diting_js::cancel_current_shared_isolate_termination();
}

/// Source revision the engine was built from (build.rs git rev-parse;
/// DITING_BUILD_COMMIT overrides for the .git-less 86quan tree).
/// Lives HERE because our build script's `rustc-env` only reaches this
/// crate's compilation — dependent crates' `option_env!` never see it
/// (the local /health "unknown" face). The build script's watches on git's
/// HEAD, the HEAD reflog, the exact branch ref, or packed-refs keep it fresh
/// per commit.
pub const BUILD_COMMIT: &str = env!("DITING_BUILD_COMMIT");

/// Clear thread-local DOM, CSS, and (when `screenshot` is enabled) text layout
/// caches on the calling thread before OS memory reclamation runs.
pub fn clear_thread_caches() {
    diting_dom::selector::clear_thread_selector_cache();
    diting_css::props::clear_js();
    diting_css::clear_thread_layer_table();
    #[cfg(feature = "screenshot")]
    diting_layout::clear_thread_text_caches();
    diting_js::clear_thread_caches();
}

/// Flush dirty storage and drop idle process-global engine caches once no
/// active sessions remain. Every evicted cache reloads lazily on demand.
pub fn flush_idle_global_caches() {
    diting_js::flush_idle_global_caches();
    diting_net::flush_idle_pools();
    #[cfg(feature = "screenshot")]
    diting_layout::clear_raster_cache();
}

/// Drop pooled HTTP/TLS clients (`diting_net::client::pool`) owned by
/// `runtime_id`. Call before shutting down a `current_thread` worker or
/// stateless `v8-page` runtime so dead Hyper H2 drivers never linger in
/// process-global pools.
pub fn flush_runtime_pools(runtime_id: diting_net::RuntimeId) {
    diting_net::flush_runtime_pools(runtime_id);
}
