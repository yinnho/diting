//! HTML reflected-attribute spec table registration (Phase B4 / Wave 12).
//!
//! Direct `DomTree` reads (`dom_read_tag_and_attr`, `dom_read_tag`,
//! `probe_dom_pre_insert`) now live directly in `diting_webidl::webidl::reflect`
//! via `dom_direct::with_dom_tree_ref` (zero `OpState` / `SharedState` hop).

use super::reflect_gen;
use diting_webidl::webidl::{self, ReflectHost};

/// Register the Chrome 157 HTML reflection spec table with `diting_webidl`.
pub fn register() {
    webidl::register_reflect_host(ReflectHost {
        specs: reflect_gen::SPECS,
    });
}
