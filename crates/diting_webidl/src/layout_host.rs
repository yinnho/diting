//! Direct Rust-to-Rust DOM host bridge (`LayoutStyleHost`), eliminating the
//! `V8 -> diting_runtime callback -> global._OPS lookup -> v8::Function::Call
//! -> diting_js op -> V8` double-trampoline on hot WebIDL paths.
//!
//! `diting_js` registers a concrete `Rc<dyn LayoutStyleHost>` per realm via
//! [`crate::set_layout_host`]. Standalone `diting_webidl` tests or snapshot-bake
//! scopes run with `None` and fall back to `_OPS` seamlessly.

use std::rc::Rc;

/// One node placement emitted by `DocumentWriteStream::write`.
#[derive(Clone, Debug)]
pub struct WritePlacement {
    pub parent: i32,
    pub node: i32,
    /// `0` = normal, `1` = open `<script>` (defer exec),
    /// `2` = open `<script>` closed (`</script>`, prepare now),
    /// `3` = complete `<script>` (stamp parser text then insert).
    pub flags: u8,
    pub script_text: Option<String>,
}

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

/// One element attribute row returned directly by [`LayoutStyleHost`] for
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
    pub overflow_clip_margin: String,
}

/// Plain Rust scan payload returned directly by [`LayoutStyleHost::scan_append`],
/// [`LayoutStyleHost::scan_insert_before`], [`LayoutStyleHost::scan_remove`], and
/// [`LayoutStyleHost::scan_subtree`] without crossing `_OPS` or allocating V8 arrays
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
    pub has_sc_opt: bool,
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
            | ((self.has_sc_opt as i32) << 17)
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

/// Shadow root metadata returned directly by [`LayoutStyleHost::shadow_root_meta`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DomShadowRootMeta {
    pub root_nid: i32,
    pub is_closed: bool,
    pub delegates_focus: bool,
    pub clonable: bool,
    pub serializable: bool,
    pub manual_slots: bool,
}

/// One loaded `FontFace` descriptor synced from `document.fonts` into the
/// native web-font registry without JSON serialization.
#[derive(Clone, Debug, Default)]
pub struct DomSyncedFontFace {
    pub id: u64,
    pub css_key: Option<String>,
    pub family: String,
    pub weight: String,
    pub stretch: String,
    pub style: String,
    pub unicode_range: String,
    pub is_manual: bool,
}

/// Typed outcome of `set_inner_html` / `set_html_unsafe` without JSON.
#[derive(Clone, Debug, Default)]
pub struct DomHtmlWrite {
    pub nd: Vec<String>,
    pub sc: Vec<i32>,
    pub detached: Vec<i32>,
    pub detached_roots: Vec<i32>,
    /// Precomputed `(HTML_HAS_* flags, has_is_attr)` from `fast_html_parse`
    /// when the single-pass fast HTML parser handled the write, avoiding a
    /// redundant `scan_inner_html_flags` + `bytes_may_have_is_attr` byte scan.
    pub fast_html_flags: Option<(u16, bool)>,
}

/// One name's resolved Window + Document named-access lookup result.
#[derive(Clone, Debug, Default)]
pub struct DomNamedBatchItem {
    pub has_window: bool,
    pub doc_matches: Vec<(i32, bool)>,
}

/// Options passed to [`LayoutStyleHost::mo_observe`] without string packing.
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

/// One queued MutationObserver record returned directly by [`LayoutStyleHost`] with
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

/// One observer's drained batch from [`LayoutStyleHost::mo_flush_drain`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomMoBatch {
    pub moid: u32,
    pub signal_only: bool,
    pub records: Vec<DomMoRecord>,
}

/// Cascaded `display` / `white-space` / `text-transform` for `innerText`.
#[derive(Clone, Debug, Default)]
pub struct DomInnerTextStyle {
    pub display: Option<String>,
    pub white_space: Option<String>,
    pub text_transform: Option<String>,
}

/// Typed `@font-face` CSS rule descriptor entry returned directly to `FontFaceSet`.
#[derive(Clone, Debug, Default)]
pub struct DomFontCssRule {
    pub key: String,
    pub family: String,
    pub base_url: String,
    pub sources: Vec<(String, String)>,
    pub descriptors: Vec<(&'static str, String)>,
    pub origin_clean: bool,
}

/// Typed result of `DOMParser` / `Document.parseHTML*` detached HTML parsing.
#[derive(Clone, Debug, Default)]
pub struct DomDetachedHtmlResult {
    pub dt: Option<[String; 3]>,
    pub quirks: bool,
    pub detached: Vec<i32>,
    pub has_details: bool,
}

/// Typed result of `DOMParser` / iframe detached strict XML parsing.
#[derive(Clone, Debug)]
pub struct DomDetachedXmlResult {
    pub root_id: i32,
    pub dt: Option<[String; 3]>,
}

/// Per-node animated custom property overrides `(nid, Vec<(prop_name, Option<value>)>)`.
pub type AnimCustomOverrides = Vec<(i32, Vec<(String, Option<String>)>)>;

/// Typed `NavigationActivation` payload passed from the host navigation commit
/// to the new realm without JSON serialization.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DomNavActivation {
    pub navigation_type: String,
    pub from_url: Option<String>,
    pub from_key: Option<String>,
    pub from_index: Option<i32>,
}

/// Fallback box width classification when no full Taffy layout rect exists.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DomFallbackWidth {
    #[default]
    Unknown,
    Shrink,
    Block,
    Explicit(f64),
}

/// Fallback float alignment & sibling offset when no full Taffy layout rect exists.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DomFallbackFloat {
    #[default]
    None,
    Left(f64),
    Right(f64),
}

/// Combined typed fallback geometry (width classification, float alignment, and
/// offsetTop estimate) for unlaid-out elements.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DomFallbackBoxGeom {
    pub width: DomFallbackWidth,
    pub float_align: DomFallbackFloat,
    pub offset_top: Option<f64>,
}

/// Typed reply for [`LayoutStyleHost::registered_prop_query`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegisteredPropReply {
    Info(Option<(String, bool, String)>),
    /// All registered properties as `(name, syntax, inherits, resolved_initial)`.
    Entries(Vec<(String, String, bool, String)>),
}

/// Result of [`LayoutStyleHost::cached_iframe_viewport`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IframeVpLookup {
    /// `nid` is connected to the main document (not inside an iframe).
    MainDoc,
    /// `nid` is inside a live iframe rooted at `root_nid` whose viewport is
    /// freshly cached for the current host layout epoch/rev.
    CachedIframe {
        root_nid: i32,
        w: f32,
        h: f32,
        no_scroll: bool,
    },
    /// `nid` is in a non-main subtree rooted at `root_nid` not yet cached.
    UncachedSubtree { root_nid: i32 },
}

/// Coordinate space / document relationship for
/// [`LayoutStyleHost::compute_intersection_batch`].
#[derive(Clone, Copy, Debug)]
pub enum IoBatchTargetSpace {
    /// Targets and root live in the same document (`None` = main document,
    /// `Some((iframe_root_nid, (vw, vh, no_scroll)))` = same iframe document).
    SameDoc {
        iframe_root_and_vp: Option<(i32, (f32, f32, bool))>,
    },
    /// Targets live in a single-level iframe whose host `<iframe>` element
    /// (`frame_el_nid`) lives in the main document, observed by an observer
    /// whose root is the main viewport (`root_el_nid = None`) or a main-doc element.
    SingleIframeToMain {
        iframe_root_nid: i32,
        iframe_vp: (f32, f32, bool),
        frame_el_nid: i32,
        implicit_cross_origin: bool,
        same_origin_with_top: bool,
    },
}

/// Request payload for [`LayoutStyleHost::compute_intersection_batch`].
#[derive(Clone, Debug)]
pub struct IoBatchRequest<'a> {
    pub space: IoBatchTargetSpace,
    pub root_el_nid: Option<i32>,
    /// Raw root rect `[x0, y0, x1, y1]` before `rootMargin` / `scrollMargin`.
    pub raw_root: [f64; 4],
    /// Root bounds `[x0, y0, x1, y1]` after `rootMargin`.
    pub root_bounds: [f64; 4],
    /// Root clip rect `[x0, y0, x1, y1]` after `rootMargin` + root `scrollMargin`.
    pub root_clip: [f64; 4],
    /// Normalized `scrollMargin` string (e.g. `"0px 0px 0px 0px"`).
    pub scroll_margin: &'a str,
    pub target_nids: &'a [i32],
}

/// Per-target geometry returned by [`LayoutStyleHost::compute_intersection_batch`].
#[derive(Clone, Copy, Debug)]
pub struct IoBatchTargetResult {
    pub nid: i32,
    pub active: bool,
    pub rx: f64,
    pub ry: f64,
    pub rw: f64,
    pub rh: f64,
    pub ix0: f64,
    pub iy0: f64,
    pub iw: f64,
    pub ih: f64,
    pub overlaps: bool,
    pub ratio: f64,
    pub zero_root_bounds: bool,
    pub null_root_bounds: bool,
    pub used_iframe: bool,
}

/// One scrollable ancestor along an element's containing-block chain.
#[derive(Clone, Copy, Debug)]
pub struct ScrollAncestorInfo {
    pub nid: i32,
    /// Client scrollport `[top, left, width, height]` in viewport coordinates.
    pub scrollport: [f64; 4],
}

/// Pure-Rust plan returned by [`LayoutStyleHost::scroll_into_view_plan`].
#[derive(Clone, Debug)]
pub struct ScrollIntoViewPlan {
    /// `false` when the target or an ancestor has `display: none` or no box.
    pub has_box: bool,
    /// Target viewport-relative rect `[top, left, width, height]`.
    pub target_rect: [f64; 4],
    /// Effective viewport dimensions `(vw, vh)` of the element's document.
    pub viewport: (f64, f64),
    /// True if the containing-block chain stopped at a viewport-fixed barrier.
    pub hit_fixed: bool,
    /// True if the document root has smooth `scroll-behavior`, vertical
    /// `writing-mode`, or `direction: rtl`.
    pub root_non_default_scroll: bool,
    /// True if any stylesheet or inline style on target/root mentions `scroll-margin`
    /// or `scroll-padding`.
    pub has_scroll_snap_box_css: bool,
    /// True if `target` itself or any descendant is an `<img loading="...">` element.
    pub has_lazy_img: bool,
    /// True if `target` lives in an iframe subdocument.
    pub is_iframe: bool,
    /// Scrollable element ancestors along the containing-block chain (innermost first),
    /// excluding the viewport root.
    pub scroll_ancestors: Vec<ScrollAncestorInfo>,
}

/// Result of [`LayoutStyleHost::computed_style_transition_snap`]: single-borrow
/// transition duration check + optional 10-property before-change snapshot
/// (`opacity`, `color`, `background-color`, `transform`, `left`, `top`,
/// `right`, `bottom`, `width`, `height`) with `Cow::Borrowed` defaults.
#[derive(Clone, Debug)]
pub struct TransitionStyleSnap {
    pub has_positive_duration: bool,
    pub values: Option<[std::borrow::Cow<'static, str>; 10]>,
}

/// Result of [`LayoutStyleHost::hit_test_point`].
#[derive(Clone, Debug)]
pub enum HitTestPointResult {
    /// The document's `documentElement` has `display: none`.
    RootHidden,
    /// Ordered hit-test candidate `NodeId`s (topmost first).
    Hits(Vec<i32>),
}

/// Narrow, final Rust-to-Rust seam from `diting_webidl` into `diting_layout`,
/// `diting_css`, WebFont, CSP, and `document.write` parser state hosted by
/// `diting_js`.
///
/// Architectural boundary (Track D final decision):
/// - `diting_webidl` intentionally does NOT depend on `diting_layout` so
///   `diting-browser --no-default-features` compiles cleanly without the
///   `screenshot` / Taffy layout stack.
/// - 100% of pure `DomTree` reads/mutations, `Document` metadata, stylesheet
///   storage, `ScriptCtxRegistry`, `ResourceTimingRecord`, `MutationObserver`,
///   Custom Elements, and Named Access bypass this trait completely via
///   [`crate::dom_direct`], [`crate::dom_core::DomCore`], and [`crate::document`].
/// - Only layout/cascade/font/CSP/parser-write queries cross this 39-method
///   typed boundary (zero JSON, zero mock bridges).
pub trait LayoutStyleHost {
    // --- Layout invalidation, scroll, viewport/media, CSP & write-stream ---
    fn scroll_pos(&self, nid: i32, is_root: bool) -> (f64, f64);
    fn set_scroll_axis(&self, nid: i32, is_root: bool, y_axis: bool, val: f64) -> bool;
    fn has_layout_observers(&self) -> bool;
    fn invalidate_layout(&self, connected: bool);
    fn invalidate_attr_layout(&self, nid: i32, name: &str, value: Option<&str>, ns: Option<&str>);
    /// When `add` is `Some(meta)`, appends a `<meta http-equiv="Content-Security-Policy">`
    /// policy; always returns whether any CSP policy is active on the realm.
    fn csp_meta(&self, add: Option<&str>) -> bool;
    fn has_header_csp(&self) -> bool {
        false
    }
    fn set_viewport(&self, w: f32, h: f32);
    fn set_media_env(&self, features: Vec<(String, String)>, is_print: bool);
    fn document_base_url(&self) -> String;
    /// When `html` is `Some(chunk)`, feeds `document.write(chunk)` and returns
    /// inserted placements; when `None`, resets the write stream.
    fn document_write(&self, html: Option<&str>) -> Vec<WritePlacement>;

    // --- CSS computed style, custom/registered properties & animations ---
    fn computed_style_prop(&self, nid: i32, arg2: &str) -> String;
    /// Single-borrow transition probe + 10-property before-change snapshot for
    /// `on_computed_style_flush` and `ensure_before_change_snapshot` (eliminates
    /// 10× `computed_style_prop` calls, string formatting, and ancestor-map clones).
    /// - `need_snap == false`: checks only `has_positive_duration` (zero allocs).
    /// - `need_snap == true && require_duration == true`: skips snapshot when
    ///   `!has_positive_duration`.
    fn computed_style_transition_snap(
        &self,
        _nid: i32,
        _iframe_vp: Option<(f32, f32, bool)>,
        _need_snap: bool,
        _require_duration: bool,
    ) -> Option<TransitionStyleSnap> {
        None
    }
    fn computed_style_entries(&self, nid: i32, arg2: &str) -> Option<Vec<(String, String)>>;
    fn io_style_props(&self, nid: i32) -> Option<DomIoStyleProps>;
    fn dom_custom_prop_for(&self, nid: i32, arg2: &str, name: &str) -> String;
    fn dom_custom_props_all_for(&self, nid: i32, arg2: &str) -> Vec<(String, String)>;
    fn registered_prop_query(&self, name: Option<&str>) -> RegisteredPropReply;
    fn css_zoom(&self, nid: i32) -> f64;
    /// Zero-clone accumulated CSS `zoom` lookup supporting both main-document
    /// (`iframe_vp == None`) and iframe subdocuments (`iframe_vp == Some(...)`).
    fn css_zoom_in(&self, nid: i32, _iframe_vp: Option<(f32, f32, bool)>) -> f64 {
        self.css_zoom(nid)
    }
    /// Pure-Rust check for whether `nid`'s computed `display` is `"inline"` or
    /// `"inline list-item"` (non-blockified, non-contents), using zero-clone
    /// `SharedStylesRef` for both main-document and iframe subdocuments.
    fn is_inline_display(&self, _nid: i32, _iframe_vp: Option<(f32, f32, bool)>) -> Option<bool> {
        None
    }
    /// Pure-Rust check for whether `nid`'s computed `display` is `"none"`,
    /// supporting both main-document and iframe subdocuments with zero cloning.
    fn is_display_none_in(&self, _nid: i32, _iframe_vp: Option<(f32, f32, bool)>) -> Option<bool> {
        None
    }
    /// Pure-Rust flat-tree ancestor check for `display: none` on `nid` or any
    /// ancestor, supporting both main-document and iframe subdocuments.
    fn has_display_none_chain_in(
        &self,
        _nid: i32,
        _iframe_vp: Option<(f32, f32, bool)>,
    ) -> Option<bool> {
        None
    }
    /// Single-call pure-Rust fast path for `offsetWidth` (`0`), `offsetHeight`
    /// (`1`), `clientWidth` (`5`), and `clientHeight` (`6`) on connected
    /// main-document and cached-iframe elements, returning `None` when the V8
    /// fallback (viewport root, inline `font-family` probe, uncached iframe,
    /// mock layout, or SVG fallback) must run.
    fn fast_elem_box_size(&self, _nid: i32, _mode: u8) -> Option<f64> {
        None
    }
    fn anim_candidate_selectors(&self) -> Option<(String, String)>;
    fn set_live_css_time(&self, _t: Option<f64>) -> bool {
        false
    }
    fn set_anim_custom_overrides(&self, _overrides: AnimCustomOverrides) -> bool {
        false
    }
    #[allow(clippy::too_many_arguments)]
    fn add_css_transition(
        &self,
        nid: i32,
        prop: &str,
        from: &str,
        to: &str,
        duration_ms: f64,
        delay_ms: f64,
        easing: &str,
    );

    // --- Box geometry, hit-testing, paint order & innerText ---
    fn layout_rect(&self, nid: i32, iframe_vp: Option<(f32, f32, bool)>) -> Option<[f64; 4]>;
    fn local_geom(&self, nid: i32, iframe_vp: Option<(f32, f32, bool)>) -> Option<[f64; 10]>;
    fn iframe_host_geom(&self, nid: i32, parent_vp: &str) -> Option<[f64; 15]>;
    fn client_offset_geom(&self, nid: i32, arg2: &str) -> Option<[f64; 6]>;
    fn viewport_bars(&self, nid: i32, arg2: &str) -> Option<[f64; 6]>;
    fn scroll_extent(&self, nid: i32, arg2: &str) -> Option<[f64; 2]>;
    fn implicit_root_viewport(&self) -> Option<(f64, f64)>;
    fn fallback_box_geom(&self, nid: i32, need_offset_top: bool) -> DomFallbackBoxGeom;
    fn is_viewport_fixed(&self, nid: i32) -> bool;
    fn is_scroll_container(&self, nid: i32, iframe_vp: &str) -> bool;
    fn scrollbar_hit(&self, nid: i32, x: f32, y: f32, ivp: &str) -> Option<(u8, f64)>;
    fn text_elem_rects(&self, is_text: bool, nid: i32, from: u32, to: u32)
    -> Option<Vec<[f64; 4]>>;
    fn paint_order(&self) -> Vec<i32>;
    fn event_offset(&self, nid: i32, px: f32, py: f32) -> Option<[f64; 2]>;
    fn observer_geom_stamp(&self) -> String;
    fn inner_text(&self, nid: i32) -> Option<String>;
    fn inner_text_style(&self, nid: i32) -> Option<DomInnerTextStyle>;

    // --- Web fonts (`FontFace` / `FontFaceSet`) ---
    fn font_validate(&self, id: u64, payload: &str) -> bool;
    fn font_sync(&self, doc_nid: u32, faces: Vec<DomSyncedFontFace>);
    fn font_css_rules(&self, doc_nid: u32, base_url_hint: &str) -> Vec<DomFontCssRule>;
    fn font_used_families(&self, _doc_nid: u32, _base_url_hint: &str) -> Vec<String> {
        Vec::new()
    }
    /// Collect matched CSS image / external SVG resource URLs from sheets in `doc_nid`:
    /// returns `(resolved_url_no_frag, is_cors_svg, origin_clean)`.
    fn css_demand_resources(&self, _doc_nid: u32) -> Vec<(String, bool, bool)> {
        Vec::new()
    }
    /// Purge dead canvas pixel buffers for unloaded iframe subtrees (`Some(nids)`)
    /// or after GC `DomTree::free_subtree` sweeps (`None`, checks `DomTree::with_node`).
    fn purge_dead_canvas_nodes(&self, _nids: Option<&std::collections::HashSet<u32>>) {}
    /// Hint the host allocator (e.g. mimalloc `mi_collect(true)`) to return
    /// freshly freed heap pages to the OS after GC reclaims dead subtrees.
    fn release_allocator_memory(&self) {}

    // --- Fast-path cached iframe viewport, IO batch, scrollIntoView, offsetParent,
    //     cascade-free hit-testing, and synchronous iframe cache teardown ---
    fn cached_iframe_viewport(&self, _nid: i32) -> Option<IframeVpLookup> {
        None
    }
    fn store_iframe_viewport(&self, _root_nid: i32, _w: f32, _h: f32, _no_scroll: bool) {}
    fn compute_intersection_batch(&self, _req: &IoBatchRequest<'_>) -> Vec<IoBatchTargetResult> {
        Vec::new()
    }
    fn io_v2_doc_rects(
        &self,
        _doc_root_nid: Option<i32>,
        _iframe_vp: Option<(f32, f32, bool)>,
    ) -> Option<Vec<(i32, [f64; 4])>> {
        None
    }
    fn offset_parent_nid(
        &self,
        _nid: i32,
        _iframe_vp: Option<(f32, f32, bool)>,
    ) -> Option<Option<i32>> {
        None
    }
    fn scroll_into_view_plan(
        &self,
        _nid: i32,
        _iframe_vp: Option<(f32, f32, bool)>,
    ) -> Option<ScrollIntoViewPlan> {
        None
    }
    fn hit_test_point(
        &self,
        _doc_root_nid: i32,
        _iframe_vp: Option<(f32, f32, bool)>,
        _x: f32,
        _y: f32,
        _plural: bool,
    ) -> Option<HitTestPointResult> {
        None
    }
    fn purge_iframe_layout_caches(&self, _old_root_nid: i32) {}
    /// HTML §8.1.7.2 "Update the rendering": flush pending incremental style+layout
    /// for a dirty mounted visible child iframe at the end of an animation frame.
    fn flush_dirty_iframe_layout(&self, _iframe_el_nid: i32, _iframe_root_nid: i32) {}
}

/// Shared trait-object handle stored on each realm's `RealmSlots` and mirrored
/// in the thread-local active-realm slot.
pub type LayoutStyleHostHandle = Rc<dyn LayoutStyleHost>;

/// Returns `true` when a live [`LayoutStyleHost`] is attached to the current
/// realm (false during V8 snapshot baking).
#[inline]
pub(crate) fn has_layout_host(scope: &v8::PinScope<'_, '_>) -> bool {
    if let Some(has) =
        crate::realm_state::with_active_realm_ref(scope, |st| st.layout_host.borrow().is_some())
    {
        return has;
    }
    crate::realm_state::realm_from_scope(scope).is_some_and(|st| st.layout_host.borrow().is_some())
}

/// Zero-`Rc`-clone fast path for short, non-reentrant [`LayoutStyleHost`] queries and
/// pure-Rust mutations that never invoke JS or re-enter V8.
#[inline]
pub(crate) fn with_layout_host_ref<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&dyn LayoutStyleHost) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) = crate::realm_state::with_active_realm_ref(scope, |st| {
        let guard = st.layout_host.borrow();
        guard.as_ref().map(|h| (f_opt.take().unwrap())(h.as_ref()))
    }) {
        return res;
    }
    let st = crate::realm_state::realm_from_scope(scope)?;
    let host = st.layout_host.borrow().clone()?;
    Some((f_opt.take().unwrap())(host.as_ref()))
}

/// Resolve the active realm's [`LayoutStyleHost`] in O(1) via the thread-local active
/// realm cache (falling back to V8 context/isolate slots for cross-context
/// callbacks). Clones the `Rc` before invoking `f` so no `RefCell` guard is
/// ever held across `f`.
#[inline]
pub(crate) fn with_layout_host<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&dyn LayoutStyleHost) -> R,
) -> Option<R> {
    let host = crate::realm_state::active_realm_fast(scope)
        .and_then(|st| st.layout_host.borrow().clone())
        .or_else(|| {
            let st = crate::realm_state::realm_from_scope(scope)?;

            st.layout_host.borrow().clone()
        })?;
    Some(f(host.as_ref()))
}
