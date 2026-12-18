//! Direct Rust-to-Rust DOM host bridge (`DomHost`), eliminating the
//! `V8 -> diting_runtime callback -> global._OPS lookup -> v8::Function::Call
//! -> diting_js op -> V8` double-trampoline on hot WebIDL paths.
//!
//! Architectural layering (ARCHITECTURE.md R1/R2): `diting_runtime` defines
//! only this thin trait and plain Rust DTOs (zero dependency on `diting_dom`,
//! `diting_css`, `diting_layout`, or `diting_js`). `diting_js` registers a
//! concrete `Rc<dyn DomHost>` per realm via [`crate::vm::Vm::set_dom_host`].
//! Standalone `diting_runtime` tests or snapshot-bake scopes run with `None` and
//! fall back to `_OPS` seamlessly.

use std::rc::Rc;

/// Combined wrapper metadata fetched in one Rust call during `_wrap(nid)`.
#[derive(Clone, Debug, Default)]
pub struct DomWrapMeta {
    pub node_type: i32,
    pub is_html_ns: bool,
    pub is_svg_ns: bool,
    pub is_mathml_ns: bool,
    pub raw_tag: String,
}

/// Custom-element `attributeChangedCallback` record returned directly as Rust
/// data (no V8 Array allocation).
#[derive(Clone, Debug)]
pub struct DomCeAttrRecord {
    pub nid: i32,
    pub local: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub ns: Option<String>,
}

/// Typed outcome of `setAttribute` / `removeAttribute` without constructing a
/// throwaway 5-property V8 object.
#[derive(Clone, Debug, Default)]
pub struct DomAttrWrite {
    pub nd: Option<Vec<String>>,
    pub ce: Option<DomCeAttrRecord>,
    pub sh: bool,
    pub mo: bool,
    pub conn: bool,
}

/// Five style properties needed by `IntersectionObserver` ancestor/target
/// evaluation, read in a single Rust borrow with zero `getComputedStyle` JS
/// Proxy or JSON serialization.
#[derive(Clone, Debug, Default)]
pub struct DomIoStyleProps {
    pub transform: String,
    pub position: String,
    pub overflow_x: String,
    pub overflow_y: String,
    pub clip_path: String,
}

/// Direct Rust-side DOM & layout host installed on each browser realm.
pub trait DomHost {
    // --- Pure integer / bool tree & state queries ---
    fn node_type(&self, nid: i32) -> i32;
    fn parent_node(&self, nid: i32) -> i32;
    fn first_child(&self, nid: i32) -> i32;
    fn last_child(&self, nid: i32) -> i32;
    fn next_sibling(&self, nid: i32) -> i32;
    fn prev_sibling(&self, nid: i32) -> i32;
    fn is_connected(&self, nid: i32) -> bool;
    fn child_count(&self, nid: i32) -> i32;
    fn scroll_x(&self, nid: i32, is_root: bool) -> f64;
    fn scroll_y(&self, nid: i32, is_root: bool) -> f64;

    // --- Tag, namespace, attribute, text & lookup reads ---
    fn raw_tag_name(&self, nid: i32) -> String;
    fn node_name(&self, nid: i32) -> String;
    fn namespace_uri(&self, nid: i32) -> Option<String>;
    fn tag_name_for_doc(&self, nid: i32, doc_is_html: bool) -> String;
    fn wrap_meta(&self, nid: i32) -> DomWrapMeta;
    fn get_attribute(&self, nid: i32, name: &str) -> Option<String>;
    fn text_content(&self, nid: i32) -> String;
    fn get_element_by_id(&self, id: &str) -> i32;
    fn document_url(&self) -> String;
    fn document_is_quirks(&self) -> bool;

    // --- Creations & mutations ---
    fn create_element(&self, name: &str, ns: &str) -> i32;
    fn create_text_node(&self, data: &str) -> i32;
    fn create_comment_node(&self, data: &str) -> i32;
    fn create_document_fragment(&self) -> i32;
    fn set_attribute(&self, nid: i32, name: &str, value: &str, ns: &str) -> DomAttrWrite;
    fn remove_attribute(&self, nid: i32, name: &str, has_ns: bool, ns: &str) -> DomAttrWrite;
    fn set_text_content(&self, nid: i32, text: &str) -> bool;
    fn set_element_text_fast(&self, nid: i32, text: &str) -> bool;
    fn dom_raw(&self, cmd: &str, arg1: &str, arg2: &str) -> String;

    // --- Selectors ---
    fn matches_selector(&self, nid: i32, selector: &str) -> Result<bool, String>;
    fn query_selector(&self, root: i32, selector: &str) -> Result<i32, String>;
    fn query_selector_all(&self, root: i32, selector: &str) -> Result<Vec<i32>, String>;
    fn closest_selector(&self, nid: i32, selector: &str) -> Result<i32, String>;

    // --- Style & geometry fast paths (zero JSON) ---
    fn computed_style_prop(&self, nid: i32, arg2: &str) -> String;
    fn computed_style_json(&self, nid: i32, arg2: &str) -> String;
    fn io_style_props(&self, nid: i32) -> Option<DomIoStyleProps>;
    fn layout_rect(&self, nid: i32) -> Option<[f64; 4]>;
    fn css_zoom(&self, nid: i32) -> f64;
    fn observer_geom_stamp(&self) -> String;
    fn stylesheet_epoch(&self) -> u64;
    fn has_inline_style(&self) -> bool;
}

/// Shared trait-object handle stored on each realm's `RealmSlots` and mirrored
/// in the thread-local active-realm slot.
pub type DomHostHandle = Rc<dyn DomHost>;

/// Resolve the active realm's [`DomHost`] in O(1) via the thread-local active
/// realm cache (falling back to V8 context/isolate slots for cross-context
/// callbacks). Clones the `Rc` before invoking `f` so no `RefCell` guard is
/// ever held across `f`.
#[inline]
pub(crate) fn with_dom_host<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&dyn DomHost) -> R,
) -> Option<R> {
    let host = crate::vm::active_dom_host_fast(scope).or_else(|| {
        let slots = crate::vm::realm_slots_from_scope(scope)?;
        let h = slots.dom_host.borrow().clone();
        h
    })?;
    Some(f(host.as_ref()))
}
