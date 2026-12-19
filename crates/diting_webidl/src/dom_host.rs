//! Direct Rust-to-Rust DOM host bridge (`DomHost`), eliminating the
//! `V8 -> diting_runtime callback -> global._OPS lookup -> v8::Function::Call
//! -> diting_js op -> V8` double-trampoline on hot WebIDL paths.
//!
//! `diting_js` registers a concrete `Rc<dyn DomHost>` per realm via
//! [`crate::set_dom_host`]. Standalone `diting_webidl` tests or snapshot-bake
//! scopes run with `None` and fall back to `_OPS` seamlessly.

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

/// Shadow root metadata returned directly by [`DomHost::shadow_root_meta`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DomShadowRootMeta {
    pub root_nid: i32,
    pub is_closed: bool,
    pub delegates_focus: bool,
    pub clonable: bool,
    pub serializable: bool,
    pub manual_slots: bool,
}

/// Typed outcome of `set_inner_html` / `set_html_unsafe` without JSON.
#[derive(Clone, Debug, Default)]
pub struct DomHtmlWrite {
    pub nd: Vec<String>,
    pub sc: Vec<i32>,
}

/// One name's resolved Window + Document named-access lookup result.
#[derive(Clone, Debug, Default)]
pub struct DomNamedBatchItem {
    pub has_window: bool,
    pub doc_matches: Vec<(i32, bool)>,
}

/// Options passed to [`DomHost::mo_observe`] without string packing.
#[derive(Clone, Debug, Default)]
pub struct DomMoObserve {
    pub child_list: bool,
    pub attributes: bool,
    pub character_data: bool,
    pub subtree: bool,
    pub attribute_old_value: bool,
    pub character_data_old_value: bool,
    pub signal_only: bool,
    pub attribute_filter: Option<Vec<String>>,
}

/// One queued MutationObserver record returned directly by [`DomHost`] with
/// zero JSON serialization or `v8::json::parse`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomMoRecord {
    pub seq: u64,
    pub kind: &'static str,
    pub target: i32,
    pub added: Vec<i32>,
    pub removed: Vec<i32>,
    pub attr_name: Option<String>,
    pub attr_ns: Option<String>,
    pub eff_old: Option<String>,
    pub prev: Option<i32>,
    pub next: Option<i32>,
}

/// One observer's drained batch from [`DomHost::mo_flush_drain`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomMoBatch {
    pub moid: u32,
    pub signal_only: bool,
    pub records: Vec<DomMoRecord>,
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
    fn has_attribute(&self, nid: i32, name: &str) -> bool {
        self.get_attribute(nid, name).is_some()
    }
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
    fn create_known_html_element(&self, tag_id: u8) -> i32 {
        match crate::dom_wrapper::html_tag_pair(tag_id) {
            Some((lower, _)) => self.create_element(lower, "http://www.w3.org/1999/xhtml"),
            None => -1,
        }
    }
    fn create_text_node(&self, data: &str) -> i32;
    fn create_comment_node(&self, data: &str) -> i32;
    fn create_document_fragment(&self) -> i32;
    fn set_attribute(&self, nid: i32, name: &str, value: &str, ns: &str) -> DomAttrWrite;
    fn remove_attribute(&self, nid: i32, name: &str, has_ns: bool, ns: &str) -> DomAttrWrite;
    fn set_text_content(&self, nid: i32, text: &str) -> bool;
    fn set_element_text_fast(&self, nid: i32, text: &str) -> bool;
    fn set_element_text_fast_checked(
        &self,
        nid: i32,
        text: &str,
        _is_live: &dyn Fn(i32) -> bool,
    ) -> bool {
        self.set_element_text_fast(nid, text)
    }
    fn has_css_anim_or_transition(&self) -> bool {
        true
    }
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

    // --- Typed Shadow / Tree / Subtree / Order queries (Wave 5C-1) ---
    fn shadow_root_of(&self, nid: i32) -> i32;
    fn shadow_root_meta(&self, host_nid: i32) -> Option<DomShadowRootMeta>;
    fn shadow_host_of(&self, nid: i32) -> i32;
    fn tree_scope_root(&self, nid: i32) -> i32;
    fn shadow_including_root(&self, nid: i32) -> i32;
    fn shadow_including_elements(&self, root_nid: i32, filter: &str) -> Vec<i32>;
    fn node_root(&self, nid: i32) -> i32;
    fn compare_order(&self, a: i32, b: i32) -> i32;
    fn next_in_subtree(&self, nid: i32, root: i32) -> i32;
    fn prev_in_subtree(&self, nid: i32, root: i32) -> i32;
    fn next_after_subtree(&self, nid: i32, root: i32) -> i32;
    fn element_children(&self, nid: i32) -> Vec<i32>;
    fn element_nav(&self, nid: i32, kind: i32) -> i32;

    // --- Typed Attributes / Cloning / Template / Doctype / HTML ---
    fn attribute_names(&self, nid: i32) -> Vec<String>;
    fn clone_node(&self, nid: i32, deep: bool) -> i32;
    fn template_contents(&self, nid: i32) -> i32;
    fn doctype_info(&self, nid: i32) -> Option<(String, String, String)>;
    fn inner_html(&self, nid: i32) -> String;
    fn outer_html(&self, nid: i32) -> String;
    fn get_html(
        &self,
        nid: i32,
        serializable_shadow_roots: bool,
        shadow_root_nids: &[i32],
    ) -> String;
    fn set_inner_html(&self, nid: i32, html: &str, allow_dsd: bool) -> DomHtmlWrite;

    // --- Typed Document metadata / Write stream / Script / State ---
    fn create_document(&self) -> i32;
    fn document_node_id(&self) -> i32;
    fn document_element(&self) -> i32;
    fn document_referrer(&self) -> String;
    fn document_base_url(&self) -> String;
    fn document_encoding(&self) -> String;
    fn document_content_type(&self) -> String;
    fn set_document_title(&self, title: &str);
    fn document_write(&self, html: &str) -> Vec<(i32, i32)>;
    fn document_write_reset(&self);
    fn current_script_nid(&self) -> i32;
    fn mark_script_started(&self, nid: i32) -> bool;

    // --- Typed Named Access ---
    fn named_lookup(&self, name: &str) -> Vec<i32>;
    fn named_lookup_ex(&self, name: &str, doc: bool) -> Vec<(i32, bool)>;
    fn named_prime(&self) -> (Vec<String>, Vec<String>);
    fn named_resolve_batch(&self, names: &[String]) -> Vec<DomNamedBatchItem>;

    // --- Typed Live / Popover / Focus / Selection state ---
    fn set_live_value(&self, nid: i32, value: &str);
    fn set_popover_open(&self, nid: i32, open: bool);
    fn focus_state(&self) -> (i32, bool, bool);
    fn set_focus_visible(&self, nid: i32, focused: bool, visible: bool, was_kbd: i32);

    // --- Typed Custom Elements state ---
    fn ce_registry_alloc(&self) -> u32;
    fn ce_define_observed(&self, rid: u32, name: &str, observed: &[String]);
    fn ce_query(&self, nid: i32) -> (bool, bool, u32);
    fn ce_mark(&self, nid: i32, upgraded: bool, connected: bool, rid: Option<u32>);
    fn ce_bind(&self, nid: i32, rid: u32);
    fn ce_bind_query(&self, nid: i32) -> i64;
    fn ce_upgrade_attrs(&self, nid: i32) -> Vec<(String, String, Option<String>)>;

    // --- Typed CSS custom & registered properties ---
    fn dom_custom_prop(&self, nid: i32, name: &str) -> String;
    fn dom_custom_props_all(&self, nid: i32) -> Vec<(String, String)>;
    fn dom_custom_prop_for(&self, nid: i32, arg2: &str, name: &str) -> String;
    fn dom_custom_props_all_for(&self, nid: i32, arg2: &str) -> Vec<(String, String)>;
    fn registered_prop_info(&self, name: &str) -> Option<(String, bool, String)>;
    fn registered_prop_names(&self) -> Vec<String>;

    // --- Typed hot geometry, text, slot, script-ctx & MutationObserver bridges (Wave 6C) ---
    fn local_geom(&self, nid: i32) -> Option<[f64; 10]>;
    fn inner_text(&self, nid: i32) -> Option<String>;
    fn assigned_nodes(&self, nid: i32) -> Option<Vec<i32>>;
    fn push_script_ctx(&self, base_url: &str, nonce: &str);
    fn pop_script_ctx(&self);
    fn register_script_ctx(&self, url: &str, base_url: &str, nonce: &str);
    fn mo_new(&self) -> i32;
    fn mo_observe(&self, moid: u32, target: u32, opts: DomMoObserve) -> i32;
    fn mo_disconnect(&self, moid: u32) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn mo_notify(
        &self,
        kind: &str,
        target: u32,
        added: &[i32],
        removed: &[i32],
        attr_name: Option<&str>,
        old_value: Option<&str>,
        prev: i32,
        next: i32,
    ) -> bool;
    fn mo_flush_drain(&self) -> Vec<DomMoBatch>;
    fn mo_take_records(&self, moid: u32) -> Vec<DomMoRecord>;
}

/// Shared trait-object handle stored on each realm's `RealmSlots` and mirrored
/// in the thread-local active-realm slot.
pub type DomHostHandle = Rc<dyn DomHost>;

/// Zero-`Rc`-clone, zero-`CallbackScope` fast path for V8 Fast API callbacks
/// that hold an isolate address (`options.isolate_unchecked()`).
#[inline]
pub(crate) fn with_dom_host_by_addr<R>(
    addr: usize,
    f: impl FnOnce(&dyn DomHost) -> R,
) -> Option<R> {
    crate::realm_state::with_active_realm_addr(addr, |st| {
        let guard = st.dom_host.borrow();
        guard.as_ref().map(|h| f(h.as_ref()))
    })
    .flatten()
}

/// Zero-`Rc`-clone fast path for short, non-reentrant [`DomHost`] queries and
/// pure-Rust mutations that never invoke JS or re-enter V8.
#[inline]
pub(crate) fn with_dom_host_ref<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&dyn DomHost) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) = crate::realm_state::with_active_realm_ref(scope, |st| {
        let guard = st.dom_host.borrow();
        guard.as_ref().map(|h| (f_opt.take().unwrap())(h.as_ref()))
    }) {
        return res;
    }
    let st = crate::realm_state::realm_from_scope(scope)?;
    let host = st.dom_host.borrow().clone()?;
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
    let host = crate::realm_state::active_realm_fast(scope)
        .and_then(|st| st.dom_host.borrow().clone())
        .or_else(|| {
            let st = crate::realm_state::realm_from_scope(scope)?;
            let h = st.dom_host.borrow().clone();
            h
        })?;
    Some(f(host.as_ref()))
}
