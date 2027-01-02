//! The V8 module machinery — ES module compilation, graph loading, dynamic
//! `import()`, and top-level-await evaluation.
//!
//! Pure-Rust module types (`ModuleSpecifier`, `ModuleId`, `ModuleLoader`,
//! `ImportMap`, `ScriptHostOptions`, WHATWG specifier/MIME/origin helpers)
//! live in [`diting_runtime_core::modules`] and are re-exported here so V8
//! and Yinglong share identical module resolution and loader contracts.

pub use diting_runtime_core::modules::{
    ImportMap, ModuleId, ModuleLoadId, ModuleLoadResponse, ModuleLoader, ModuleLoaderError,
    ModuleSource, ModuleSpecifier, RequestedModuleType, ScriptHostOptions, apply_redirect_fragment,
    decode_utf8_bom_only, import_map, is_javascript_mime_essence, is_valid_json_mime,
    resolve_import, resolve_module_specifier_str, whatwg_url_origin, whatwg_url_origin_str,
};

/// Why a V8 module op failed. `Exception` carries a live V8 exception
/// (compile error, instantiation error, evaluation throw) that must be
/// re-thrown/rejected VERBATIM; `Loader` is a message-shaped failure
/// (resolution, fetch) that renders as a TypeError on the dynamic-import
/// path — Chrome's face for both resolution and network failures.
/// `Terminated` is the watchdog interrupt (no exception object exists).
pub(crate) enum ModuleError {
    Exception(v8::Global<v8::Value>),
    Loader(ModuleLoaderError),
    Terminated,
}

pub mod child_graph;
pub(crate) mod dynamic;
pub(crate) mod eval;
pub mod host_options;
pub(crate) mod load;
pub(crate) mod map;

pub use child_graph::{
    ChildCompileError, ChildEvalOutcome, ChildModEntry, ChildModuleGraph, ChildModuleRequest,
    eval_synthetic_default,
};
pub use dynamic::import_module_dynamically;
pub use eval::ModuleEvalError;
pub use host_options::ScriptHostOptionsV8Ext;
pub use map::{ImportAttrError, ModuleMap, parse_import_attributes};
