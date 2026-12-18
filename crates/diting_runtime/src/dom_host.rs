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

/// One element attribute row returned directly by [`DomHost`] for
/// `NamedNodeMap` / `Element.attributes` without JSON serialization.
#[derive(Clone, Debug, Default)]
pub struct DomAttrRow {
    pub ns: Option<String>,
    pub prefix: Option<String>,
    pub local: String,
    pub qname: String,
    pub value: String,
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

/// Plain Rust scan payload returned directly by [`DomHost::scan_append`],
/// [`DomHost::scan_insert_before`], [`DomHost::scan_remove`], and
/// [`DomHost::scan_subtree`] without crossing `_OPS` or allocating V8 arrays
/// for `a` (wrapper promote/demote) or `sc` (slotchange).
#[derive(Clone, Debug, Default)]
pub struct DomScanPayload {
    pub conn: bool,
    pub moved_conn: bool,
    pub mo: bool,
    pub s: Vec<i32>,
    pub l: Vec<i32>,
    pub y: Vec<i32>,
    pub f: Vec<i32>,
    pub e: Vec<i32>,
    pub a: Vec<i32>,
    pub ce: Vec<(i32, u8)>,
    pub dce: Vec<i32>,
    pub nd: Vec<String>,
    pub sc: Vec<i32>,
    pub select_parent: bool,
    pub has_base: bool,
    pub has_dialog: bool,
    pub has_link: bool,
    pub has_details: bool,
    pub has_csp: bool,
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
    fn attributes_info(&self, nid: i32) -> Vec<DomAttrRow>;
    fn attribute_count(&self, nid: i32) -> usize;
    fn attribute_at(&self, nid: i32, idx: usize) -> Option<DomAttrRow>;
    fn attribute_by_qname(&self, nid: i32, qname: &str) -> Option<DomAttrRow>;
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

    // --- Wrapper GC & direct tree-mutation scans ---
    fn free_subtree(&self, root: i32) -> bool;
    fn scan_append(&self, parent: i32, child: i32, batch: bool) -> DomScanPayload;
    fn scan_insert_before(&self, new_node: i32, ref_node: i32, batch: bool) -> DomScanPayload;
    fn scan_remove(&self, child: i32, expected_parent: i32, batch: bool) -> Option<DomScanPayload>;
    fn scan_subtree(&self, nid: i32) -> DomScanPayload;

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
    fn client_offset_geom(&self, nid: i32, arg2: &str) -> Option<[f64; 6]>;
    fn viewport_bars(&self, nid: i32, arg2: &str) -> Option<[f64; 6]>;
    fn scroll_extent(&self, nid: i32, arg2: &str) -> Option<[f64; 2]>;
    fn implicit_root_viewport(&self) -> Option<(f64, f64)>;
    fn css_zoom(&self, nid: i32) -> f64;
    fn observer_geom_stamp(&self) -> String;
    fn stylesheet_epoch(&self) -> u64;
    fn has_inline_style(&self) -> bool;
    fn anim_candidate_selectors(&self) -> Option<(String, String)>;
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
