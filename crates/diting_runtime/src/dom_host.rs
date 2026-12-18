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
    pub sc: Vec<i32>,
    pub conn: bool,
}

impl DomAttrWrite {
    /// True iff any post-write JS reaction (`_namedDelta`, custom-element
    /// `attributeChangedCallback`, `MutationObserver` arm, or shadow-DOM
    /// `slotchange`) must fire.
    #[inline]
    pub fn has_reactions(&self) -> bool {
        self.mo || self.ce.is_some() || self.nd.is_some() || !self.sc.is_empty()
    }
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

impl DomScanPayload {
    /// Bitmask matching `encode_dom_scan_payload` / `domcore_scan_d2.rs`.
    #[inline]
    pub fn bits(&self) -> i32 {
        (self.conn as i32)
            | ((self.moved_conn as i32) << 1)
            | ((self.mo as i32) << 2)
            | ((!self.s.is_empty() as i32) << 3)
            | ((!self.l.is_empty() as i32) << 4)
            | ((!self.y.is_empty() as i32) << 5)
            | ((!self.f.is_empty() as i32) << 6)
            | ((!self.ce.is_empty() as i32) << 7)
            | ((!self.dce.is_empty() as i32) << 8)
            | ((!self.nd.is_empty() as i32) << 9)
            | (((self.e.len() > 1) as i32) << 10)
            | ((self.select_parent as i32) << 11)
            | ((self.has_base as i32) << 12)
            | ((self.has_dialog as i32) << 13)
            | ((self.has_link as i32) << 14)
            | ((self.has_details as i32) << 15)
            | ((self.has_csp as i32) << 16)
    }

    /// True if ANY post-mutation JS reaction beyond wrapper promote/demote,
    /// `slotchange`, animation check, and FACE sync needs to execute.
    #[inline]
    pub fn has_post_reactions(&self) -> bool {
        self.moved_conn
            || self.mo
            || !self.s.is_empty()
            || !self.l.is_empty()
            || !self.y.is_empty()
            || !self.f.is_empty()
            || !self.ce.is_empty()
            || !self.dce.is_empty()
            || !self.nd.is_empty()
            || self.select_parent
            || self.has_base
            || self.has_dialog
            || self.has_link
            || self.has_details
            || self.has_csp
    }
}

/// Result of bulk-appending all plain children of a `DocumentFragment` into a
/// native `DomTree` Element or DocumentFragment in one tight Rust pass.
#[derive(Clone, Debug, Default)]
pub struct DomBulkInsertResult {
    /// True if `parent` is connected to the main document.
    pub conn: bool,
    /// All moved node IDs (preorder) whose wrappers may need `Weak -> Strong`
    /// promotion when `conn` is true.
    pub promote_nids: Vec<i32>,
    /// Touched named-access registry keys (only non-empty when `conn` is true
    /// and a moved node carried an `id`/`name` attribute).
    pub nd: Vec<String>,
    /// True if at least one child moved (false for empty fragments).
    pub moved_any: bool,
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
    fn child_nids(&self, nid: i32) -> Vec<i32>;
    fn scroll_x(&self, nid: i32, is_root: bool) -> f64;
    fn scroll_y(&self, nid: i32, is_root: bool) -> f64;
    fn mutation_epoch(&self) -> u64;
    fn bump_mutation_epoch(&self);
    fn dom_mutation_epoch(&self) -> u64;
    fn has_mutation_observers(&self) -> bool;
    fn probe_pre_insert(&self, parent: i32, node: i32) -> Option<(bool, u8)>;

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
    fn append_fragment_bulk(&self, parent: i32, frag: i32) -> Option<DomBulkInsertResult>;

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
    fn append_child_detached_fast(&self, _parent: i32, _child: i32, _allow_reparent: bool) -> bool {
        false
    }
}

/// Shared trait-object handle stored on each realm's `RealmSlots` and mirrored
/// in the thread-local active-realm slot.
pub type DomHostHandle = Rc<dyn DomHost>;

/// Zero-`Rc`-clone fast path for short, non-reentrant [`DomHost`] queries and
/// pure-Rust mutations that never invoke JS or re-enter V8.
#[inline]
pub(crate) fn with_dom_host_ref<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&dyn DomHost) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) =
        crate::vm::RealmSlots::with_active_dom_host_ref(scope, |h| (f_opt.take().unwrap())(h))
    {
        return Some(res);
    }
    let slots = crate::vm::realm_slots_from_scope(scope)?;
    let host = slots.dom_host.borrow().clone()?;
    Some((f_opt.take().unwrap())(host.as_ref()))
}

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
