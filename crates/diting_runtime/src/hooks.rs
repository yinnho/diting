//! Embedder hooks registered once by upper layers (e.g. `diting_webidl`) so
//! `diting_runtime` stays a pure V8 substrate with zero upward dependency on
//! WebIDL, DOM, or CSS crates.

use std::sync::OnceLock;

pub type InstallNativeFacesHook = fn(&mut v8::PinScope<'_, '_>, v8::Local<'_, v8::Object>);
pub type CodegenFromStringsHook = for<'s> fn(
    &mut v8::PinScope<'s, '_>,
    v8::Local<'s, v8::Value>,
    bool,
) -> v8::ModifyCodeGenerationFromStringsResult<'s>;
pub type WasmCodegenHook = for<'s> fn(&mut v8::PinScope<'s, '_>, v8::Local<'s, v8::String>) -> bool;
pub type WorkerDynamicImportHook = for<'s, 'i> fn(
    &mut v8::PinScope<'s, 'i>,
    v8::Local<'s, v8::Data>,
    v8::Local<'s, v8::Value>,
    v8::Local<'s, v8::String>,
    v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>>;
pub type WorkerCspHook =
    for<'s, 'i> fn(&mut v8::PinScope<'s, 'i>, v8::Local<'s, v8::Object>, &str, &str) -> bool;
pub type WorkerImportMetaHook = for<'s, 'i> fn(
    &mut v8::PinCallbackScope<'s, 'i>,
    v8::Local<'_, v8::Context>,
    v8::Local<'_, v8::Module>,
    v8::Local<'_, v8::Object>,
) -> bool;

/// Optional callbacks supplied by an upper Web-platform crate (such as
/// `diting_webidl`) at process startup before baking or restoring snapshots.
#[derive(Clone, Copy, Default)]
pub struct RuntimeHooks {
    /// Called at the end of `vm::bake::install_faces` on fresh VMs and
    /// snapshots to install built-in Segment 0 WebIDL faces.
    pub install_native_faces: Option<InstallNativeFacesHook>,
    /// V8 `ModifyCodeGenerationFromStringsCallback` (Trusted Types + CSP).
    pub evaluate_codegen_from_strings: Option<CodegenFromStringsHook>,
    /// V8 `AllowWasmCodeGenerationCallback` (CSP `wasm-unsafe-eval`).
    pub evaluate_wasm_codegen: Option<WasmCodegenHook>,
    /// Worker dynamic `import()` interceptor.
    pub try_worker_dynamic_import: Option<WorkerDynamicImportHook>,
    /// CSP check for dynamic module imports (`script-elem`). Returns true if allowed.
    pub check_worker_csp: Option<WorkerCspHook>,
    /// Worker `import.meta` initializer. Returns true if handled.
    pub try_init_worker_import_meta: Option<WorkerImportMetaHook>,
}

static HOOKS: OnceLock<RuntimeHooks> = OnceLock::new();
static PUBLIC_SUFFIX_CHECKER: OnceLock<fn(&str) -> bool> = OnceLock::new();
static REGISTRABLE_DOMAIN_RESOLVER: OnceLock<fn(&str) -> String> = OnceLock::new();

/// Register process-wide embedder hooks. Idempotent: the first registration wins.
pub fn register_runtime_hooks(hooks: RuntimeHooks) {
    let _ = HOOKS.set(hooks);
}

/// Register the PSL public-suffix predicate (supplied by `diting_js` from
/// `diting_net::site::is_known_public_suffix`) so lower layers (`diting_webidl`)
/// can reject public-suffix `document.domain` relaxations without depending on
/// `diting_net`.
pub fn register_public_suffix_checker(checker: fn(&str) -> bool) {
    let _ = PUBLIC_SUFFIX_CHECKER.set(checker);
}

/// Return whether `host` is a known public suffix according to the registered
/// PSL checker (falls back to `false` if no checker is registered).
#[inline]
pub fn is_known_public_suffix(host: &str) -> bool {
    PUBLIC_SUFFIX_CHECKER
        .get()
        .is_some_and(|checker| checker(host))
}

/// Register the PSL eTLD+1 registrable-domain resolver (supplied by `diting_js`
/// from `diting_net::site::registrable_domain`) so lower layers (`diting_webidl`)
/// compute schemeful sites identically to cookie/Fetch partitioning without
/// depending on `diting_net`.
pub fn register_registrable_domain_resolver(resolver: fn(&str) -> String) {
    let _ = REGISTRABLE_DOMAIN_RESOLVER.set(resolver);
}

/// Resolve `host`'s registrable domain (eTLD+1) using the registered PSL
/// resolver, returning `None` if no resolver has been registered yet.
#[inline]
pub fn registrable_domain(host: &str) -> Option<String> {
    REGISTRABLE_DOMAIN_RESOLVER
        .get()
        .map(|resolver| resolver(host))
}

#[inline]
pub(crate) fn runtime_hooks() -> Option<&'static RuntimeHooks> {
    HOOKS.get()
}
