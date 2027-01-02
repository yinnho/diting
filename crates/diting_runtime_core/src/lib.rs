//! # diting_runtime_core — Engine-agnostic (V8-free) JS runtime substrate
//!
//! Pure-Rust runtime primitives shared between the V8 runtime (`diting_runtime`)
//! and the clean-room Yinglong runtime (`diting_runtime_yl`):
//! - [`state::OpState`] / [`state::GothamState`]: typed per-realm op state bag.
//! - [`error::JsErrorBox`] / [`error::JsErrorClass`]: engine-neutral JS error mapping.
//! - [`settle::SettleQueue`] / [`settle::Stats`]: interrupt-safe async op settlement queue.
//! - [`driver::OpDriver`] / [`driver::AfterTicks`]: wake-indexed `O(ready)` async op driver.
//! - [`audio_ring`]: 48 kHz lock-free `memfd_spsc` Web Audio output ring.
//! - [`psl`]: process-wide Public Suffix List hooks.
//! - [`modules`]: WHATWG module specifier resolution, import maps, [`modules::ScriptHostOptions`],
//!   and the [`modules::ModuleLoader`] trait.

pub mod audio_ring;
pub mod driver;
pub mod error;
pub mod modules;
pub mod psl;
pub mod settle;
pub mod state;

pub use driver::{AfterTicks, OpDriver};
pub use error::{JsErrorBox, JsErrorClass};
pub use modules::{
    ImportMap, ModuleId, ModuleLoadId, ModuleLoadResponse, ModuleLoader, ModuleLoaderError,
    ModuleSource, ModuleSpecifier, RequestedModuleType, ScriptHostOptions, apply_redirect_fragment,
    decode_utf8_bom_only, is_javascript_mime_essence, is_valid_json_mime, resolve_import,
    resolve_module_specifier_str, whatwg_url_origin, whatwg_url_origin_str,
};
pub use psl::{
    is_known_public_suffix, register_public_suffix_checker, register_registrable_domain_resolver,
    registrable_domain,
};
pub use settle::{MAX_DELIVERY_ATTEMPTS, SettleQueue, Stats};
pub use state::{GothamState, OpState};
