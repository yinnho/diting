use diting_html5ever::{LocalName, Namespace, QualName};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DOM_TREE_ID: AtomicU64 = AtomicU64::new(1);

use super::selector::{MatchCacheBox, MatchDirty};

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(pub u32);

// Generational arena layout (Phase 5 刀17): [7 bits generation][24 bits
// slot]. Bit 31 therefore never sets, keeping every nid positive through the
// i32 scan payloads and typed op args. Slots recycle through free_list as
// before, but a freed slot's generation advances — a stale NodeId (held by
// a JS wrapper or an unpurged side table) mismatches the live generation and
// reads as dead instead of ALIASING the recycled node. The side-table purge
// discipline that used to be correctness-critical (scroll_offsets, shadow
// registry, ce_state, …) becomes optional hygiene: forgetting it leaks a
// dead-keyed entry instead of corrupting a live node. 24 bits of slot is
// 16.7M concurrent nodes per document; the generation wraps after 128 frees
// of the same slot, a documented residual window that requires a stale
// reference to survive exactly 128 recycles of one slot.
pub(crate) const SLOT_MASK: u32 = (1 << 24) - 1;
pub(crate) const GEN_SHIFT: u32 = 24;
pub(crate) const GEN_MASK_U8: u8 = 0x7f;

impl NodeId {
    /// Boundary passthrough: the value is already generation-tagged (either
    /// it came from this tree or it is garbage that generation validation
    /// will read as dead).
    pub fn new(val: u32) -> Self {
        NodeId(val)
    }

    pub(crate) fn from_slot(slot: u32, generation: u8) -> Self {
        NodeId((((generation & GEN_MASK_U8) as u32) << GEN_SHIFT) | (slot & SLOT_MASK))
    }

    pub fn index(self) -> usize {
        (self.0 & SLOT_MASK) as usize
    }

    pub fn generation(self) -> u8 {
        (self.0 >> GEN_SHIFT) as u8
    }

    pub fn raw(self) -> u32 {
        self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({})", self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    pub name: QualName,
    pub value: String,
}

impl Attribute {
    #[inline(always)]
    pub fn qualified_name_eq(&self, name: &str) -> bool {
        match self.name.prefix.as_deref().filter(|p| !p.is_empty()) {
            Some(prefix) => {
                name.len() == prefix.len() + self.name.local.len() + 1
                    && name.starts_with(prefix)
                    && name.as_bytes().get(prefix.len()) == Some(&b':')
                    && &name[prefix.len() + 1..] == self.name.local.as_str()
            }
            None => self.name.local.as_str() == name,
        }
    }
}

#[derive(Clone, Debug)]
pub enum NodeData {
    Document,
    /// A document fragment — `createDocumentFragment`, template contents,
    /// shadow roots. Not a document: the shadow-including root test for
    /// connectivity fails here, which is what keeps scripts inert inside
    /// detached fragments and template contents.
    DocumentFragment,
    Doctype {
        name: String,
        public_id: String,
        system_id: String,
    },
    Element {
        name: QualName,
        attrs: Vec<Attribute>,
        template_contents: Option<NodeId>,
        mathml_annotation_xml_integration_point: bool,
        /// A form control's dirty value (`el.value = x`) mirrored from the
        /// bootstrap's prototype setter. Deliberately NOT an attribute: it
        /// must stay invisible to `getAttribute`/`outerHTML`/CSS selectors
        /// (Chrome keeps the dirty value out of the DOM the same way), while
        /// the paint walk reads it to draw the text an input/textarea shows.
        live_value: Option<String>,
        /// A checkbox/radio's dirty checkedness (`el.checked = x`), same
        /// mirror posture as [`NodeData::Element::live_value`]: `None` means
        /// "never dirtied" and readers fall back to the parsed `checked`
        /// attribute — the exact precedence the JS getter resolves with.
        live_checked: Option<bool>,
        /// A checkbox's `indeterminate` IDL state (`el.indeterminate = x`),
        /// mirrored so `:indeterminate` can match; never an attribute.
        live_indeterminate: bool,
    },
    Text {
        contents: String,
    },
    Comment {
        contents: String,
    },
    ProcessingInstruction {
        target: String,
        data: String,
    },
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub child_count: u32,
    pub data: NodeData,
}

impl Node {
    pub fn is_document(&self) -> bool {
        matches!(self.data, NodeData::Document)
    }

    pub fn is_element(&self) -> bool {
        matches!(self.data, NodeData::Element { .. })
    }

    pub fn is_text(&self) -> bool {
        matches!(self.data, NodeData::Text { .. })
    }

    pub fn as_element(&self) -> Option<&QualName> {
        match &self.data {
            NodeData::Element { name, .. } => Some(name),
            _ => None,
        }
    }

    pub fn attrs(&self) -> Option<&[Attribute]> {
        match &self.data {
            NodeData::Element { attrs, .. } => Some(attrs),
            _ => None,
        }
    }

    pub fn get_attribute(&self, name: &str) -> Option<&str> {
        self.attrs()?.iter().find_map(|a| {
            if a.qualified_name_eq(name) {
                Some(a.value.as_str())
            } else {
                None
            }
        })
    }

    pub fn set_attribute(&mut self, name: &str, value: String) {
        if let NodeData::Element { attrs, .. } = &mut self.data {
            // Match by qualified name: a parsed namespaced attribute is stored
            // with a separate prefix (xlink:href -> prefix="xlink", local="href"),
            // so matching on local name alone would miss it and push a duplicate.
            if let Some(attr) = attrs.iter_mut().find(|a| a.qualified_name_eq(name)) {
                attr.value = value;
            } else {
                attrs.push(Attribute {
                    name: QualName::new(None, Namespace::default(), LocalName::from(name)),
                    value,
                });
            }
        }
    }

    /// Update an existing attribute's `String` buffer in place (zero allocation)
    /// or insert a new null-namespace attribute using static atoms for hot names.
    pub fn set_attribute_str(&mut self, name: &str, value: &str) {
        if let NodeData::Element { attrs, .. } = &mut self.data {
            if let Some(attr) = attrs.iter_mut().find(|a| a.qualified_name_eq(name)) {
                attr.value.clear();
                attr.value.push_str(value);
            } else {
                let local = match name {
                    "class" => diting_html5ever::local_name!("class"),
                    "id" => diting_html5ever::local_name!("id"),
                    "style" => diting_html5ever::local_name!("style"),
                    "href" => diting_html5ever::local_name!("href"),
                    "src" => diting_html5ever::local_name!("src"),
                    "type" => diting_html5ever::local_name!("type"),
                    "name" => diting_html5ever::local_name!("name"),
                    "value" => diting_html5ever::local_name!("value"),
                    _ => LocalName::from(name),
                };
                attrs.push(Attribute {
                    name: QualName::new(None, Namespace::default(), local),
                    value: value.to_string(),
                });
            }
        }
    }

    pub fn live_value(&self) -> Option<&str> {
        match &self.data {
            NodeData::Element { live_value, .. } => live_value.as_deref(),
            _ => None,
        }
    }

    pub fn set_live_value(&mut self, value: String) {
        if let NodeData::Element { live_value, .. } = &mut self.data {
            *live_value = Some(value);
        }
    }

    pub fn clear_live_value(&mut self) {
        if let NodeData::Element { live_value, .. } = &mut self.data {
            *live_value = None;
        }
    }

    pub fn live_checked(&self) -> Option<bool> {
        match &self.data {
            NodeData::Element { live_checked, .. } => *live_checked,
            _ => None,
        }
    }

    pub fn live_indeterminate(&self) -> bool {
        match &self.data {
            NodeData::Element {
                live_indeterminate, ..
            } => *live_indeterminate,
            _ => false,
        }
    }

    pub fn set_live_indeterminate(&mut self, v: bool) {
        if let NodeData::Element {
            live_indeterminate, ..
        } = &mut self.data
        {
            *live_indeterminate = v;
        }
    }

    pub fn set_live_checked(&mut self, checked: bool) {
        if let NodeData::Element { live_checked, .. } = &mut self.data {
            *live_checked = Some(checked);
        }
    }

    pub fn get_attribute_ns(&self, ns: &str, local: &str) -> Option<&str> {
        self.attrs()?.iter().find_map(|a| {
            if a.name.ns.as_str() == ns && a.name.local.as_str() == local {
                Some(a.value.as_str())
            } else {
                None
            }
        })
    }

    pub fn set_attribute_ns(&mut self, ns: &str, qualified: &str, value: String) {
        if let NodeData::Element { attrs, .. } = &mut self.data {
            let (prefix, local) = if ns.is_empty() {
                (None, qualified)
            } else {
                match qualified.split_once(':') {
                    Some((p, l)) => (Some(diting_html5ever::Prefix::from(p)), l),
                    None => (None, qualified),
                }
            };
            if let Some(attr) = attrs
                .iter_mut()
                .find(|a| a.name.ns.as_str() == ns && a.name.local.as_str() == local)
            {
                // WHATWG DOM: replacing an existing attribute by (ns, localName)
                // preserves its original prefix.
                attr.value = value;
            } else {
                attrs.push(Attribute {
                    name: QualName::new(prefix, Namespace::from(ns), LocalName::from(local)),
                    value,
                });
            }
        }
    }

    /// WHATWG DOM `set an attribute` (`setAttributeNode` / `setAttributeNodeNS`):
    /// replaces an existing attribute matching `(ns, localName)` in place WITH
    /// the replacement `Attr`'s prefix and value, leaving other attributes that
    /// shared the previous qualified name untouched.
    pub fn replace_attribute_node_ns(&mut self, ns: &str, qualified: &str, value: String) {
        if let NodeData::Element { attrs, .. } = &mut self.data {
            let (prefix, local) = if ns.is_empty() {
                (None, qualified)
            } else {
                match qualified.split_once(':') {
                    Some((p, l)) => (Some(diting_html5ever::Prefix::from(p)), l),
                    None => (None, qualified),
                }
            };
            if let Some(attr) = attrs
                .iter_mut()
                .find(|a| a.name.ns.as_str() == ns && a.name.local.as_str() == local)
            {
                attr.name = QualName::new(prefix, Namespace::from(ns), LocalName::from(local));
                attr.value = value;
            } else {
                attrs.push(Attribute {
                    name: QualName::new(prefix, Namespace::from(ns), LocalName::from(local)),
                    value,
                });
            }
        }
    }

    pub fn remove_attribute_ns(&mut self, ns: &str, local: &str) {
        if let NodeData::Element { attrs, .. } = &mut self.data {
            attrs.retain(|a| !(a.name.ns.as_str() == ns && a.name.local.as_str() == local));
        }
    }

    pub fn text_content_of_text_node(&self) -> Option<&str> {
        match &self.data {
            NodeData::Text { contents } => Some(contents),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct DomTree {
    inner: Rc<RefCell<DomTreeInner>>,
}

pub(crate) type SubtreeShadowCacheSlot = Option<(u64, NodeId, bool)>;

pub(crate) struct DomTreeInner {
    pub(crate) nodes: Vec<Option<Node>>,
    live_nodes: usize,
    /// Per-slot generation parallel to `nodes` — see NodeId. Bumped at free
    /// time so the next allocation of the slot carries the new generation.
    pub(crate) generations: Vec<u8>,
    /// Per-slot attribute-mutation revision parallel to `nodes`. Bumped on
    /// every attribute/node mutation so `StyleMemo` can verify unchanged
    /// attributes in O(1) without rehashing every attribute string.
    pub(crate) attr_revs: Vec<u32>,
    /// Per-slot 1-byte style/layout dirty flags parallel to `nodes` (see
    /// `tree/dirty_bits.rs`). Tolerates trailing growth from `clone.rs`.
    pub(crate) dirty_bits: Vec<u8>,
    /// When true, `has_any_match_cache()` returns true so `caches.rs` /
    /// `clone.rs` route mutations through `stamp_match_dirty` to maintain
    /// `dirty_bits` even before a selector match cache exists.
    pub(crate) dirty_tracking_enabled: bool,
    /// Raw SLOT numbers awaiting lowest-first reuse via O(1) bitmap.
    pub(crate) free_list: free_bitmap::FreeSlotBitmap,
    pub(crate) document: NodeId,
    pub(crate) id_index: HashMap<String, NodeId>,
    pub(crate) dup_ids: HashSet<String>,
    /// True while `id_index` + `dup_ids` covers every element `id` reachable
    /// from the document light tree, allowing `get_element_by_id` to answer
    /// misses in O(1) without scanning all descendants.
    pub(crate) id_index_complete: bool,
    /// Monotonic counter bumped whenever any element `id` attribute or tree
    /// structure changes, invalidating `within_id_cache`.
    pub(crate) within_id_struct_gen: u64,
    /// Lazy O(1) id index for one active detached/iframe subtree root.
    pub(crate) within_id_cache: Option<Box<WithinIdCache>>,
    /// Lazy O(1) exact null-namespace attribute index for `[attr="val"]` queries.
    pub(crate) exact_attr_cache: Option<Box<id_index::ExactAttrCache>>,
    /// Exact set of live HTML `<embed|form|iframe|img|object>` nodes that carry
    /// a Document named-item candidate attribute (`name`, or `id` on `<object>`).
    pub(crate) named_doc_item_nodes: FxHashSet<NodeId>,
    /// Cached `(structure_epoch_gen, is_xml)` for `is_xml_document()`.
    pub(crate) xml_doc_cache: std::cell::Cell<Option<(u64, bool)>>,
    /// Cached `(structure_epoch_gen, has_connected_shadow_roots)` for O(1) queries.
    pub(crate) connected_shadow_cache: std::cell::Cell<Option<(u64, bool)>>,
    /// 2-slot cache of `(shadow_topo_gen, root, has_shadows)`
    /// for O(1) `subtree_has_shadow_roots(root)`.
    pub(crate) subtree_shadow_cache: std::cell::Cell<[SubtreeShadowCacheSlot; 2]>,
    /// Shadow roots are arena nodes with their own child list. They are kept
    /// outside the ordinary parent links so light-tree traversal never crosses
    /// into a shadow tree by accident.
    pub(crate) shadow_roots: FxHashMap<NodeId, ShadowRoot>,
    pub(crate) shadow_root_flags: FxHashMap<NodeId, ShadowRootFlags>,
    pub(crate) manual_slot_assignments: FxHashMap<NodeId, Vec<NodeId>>,
    pub(crate) shadow_roots_by_host: FxHashMap<NodeId, NodeId>,
    /// Constructed `CSSStyleSheet` IDs adopted on each `ShadowRoot` (keyed by
    /// `shadow_root_id`, auto-pruned on `remove` / `bulk_free`).
    pub(crate) shadow_adopted_sheets: FxHashMap<NodeId, bulk_free::AdoptedSheetIds>,
    /// Constructed `CSSStyleSheet` IDs adopted on each document root
    /// (`document` for main doc, `iframe_root` for fabricated iframe subdocs).
    pub(crate) doc_adopted_sheets: FxHashMap<NodeId, bulk_free::AdoptedSheetIds>,
    /// Reverse index from `<template>`'s `template_contents` DocumentFragment
    /// back to its host `<template>` element (WHATWG DOM §4.2.4 host-including
    /// ancestor check: prevents `t.content.appendChild(t)` cycles).
    pub(crate) template_hosts_by_contents: FxHashMap<NodeId, NodeId>,
    /// Live orphan document roots for fabricated `<iframe>` subdocuments so
    /// CSS `:root` matches each iframe's documentElement without matching
    /// arbitrary detached elements.
    pub(crate) subdoc_roots: FxHashSet<NodeId>,
    // Whether the document was parsed in (full) quirks mode; quirks makes CSS
    // class/id selectors ASCII-case-insensitive.
    pub(crate) quirks: bool,
    pub(crate) scripting_enabled: bool,
    /// The document's focused element — see [`DomTree::focused_node`].
    pub(crate) focused_node: Option<NodeId>,
    /// The element under the pointer — see [`DomTree::hovered_node`] (#152).
    pub(crate) hovered_node: Option<NodeId>,
    /// The element mid-press (mousedown → mouseup window) — see
    /// [`DomTree::active_node`] (#152).
    pub(crate) active_node: Option<NodeId>,
    /// Labeled control associated with an active `<label>` ancestor (HTML §4.16.3).
    pub(crate) active_control: Option<NodeId>,
    /// True when `:active` came from keyboard Spacebar activation (matches only
    /// `active_node` itself, never ancestor elements like `<body>`/`<html>`).
    active_self_only: bool,
    /// Decoded URL fragment that `:target` matches. Empty means the
    /// document has no fragment, so nothing is the target.
    pub(crate) css_target: String,
    /// Text selection in a text-entry control as (node, start, end) — see
    /// [`DomTree::selection`].
    selection: Option<(NodeId, usize, usize)>,
    /// Elements currently in the popover `showing` state (`showPopover()`),
    /// matching `:popover-open` and exempt from the `[popover]` UA `display: none`.
    pub(crate) open_popovers: FxHashSet<NodeId>,
    /// Currently open picker element (`<select>` / `<input>` via `showPicker()` or click)
    /// matching `:open`.
    pub(crate) open_picker: Option<NodeId>,
    /// Text nodes created as XML `<![CDATA[...]]>` sections (`nodeType === 4`),
    /// preserved across cloning/import and emitted verbatim by `serialize_xml`.
    pub(crate) cdata_nodes: FxHashSet<NodeId>,
    /// WebMCP declarative execution state: forms matching `:tool-form-active`
    /// and submit buttons matching `:tool-submit-active`.
    pub(crate) tool_forms: FxHashSet<NodeId>,
    pub(crate) tool_submits: FxHashSet<NodeId>,
    /// Autonomous custom elements upgraded or constructed via `CustomElementRegistry`
    /// (`custom` state in HTML §4.13.6), matching `:defined`.
    pub(crate) defined_custom_elements: FxHashSet<NodeId>,
    /// Per-node `ElementInternals.states` custom states matching `:state(ident)`.
    pub(crate) custom_states: FxHashMap<NodeId, HashSet<String>>,
    /// Form-associated custom elements (`static formAssociated = true`).
    pub(crate) form_associated_elements: FxHashSet<NodeId>,
    /// Parser-assigned form owners (`TreeSink::associate_with_form`, HTML §4.10.18.3),
    /// preserved across foster parenting and pruned when tree mutations separate
    /// a control from its parser form owner's home subtree.
    pub(crate) parser_form_owners: FxHashMap<NodeId, NodeId>,
    /// Reverse index `form_id -> [control_ids]` so `detach()` only checks
    /// parser-assigned form ownership for nodes inside the detached subtree.
    pub(crate) parser_form_by_form: FxHashMap<NodeId, Vec<NodeId>>,
    /// Nesting depth of active `TreeSink` reparenting operations so adoption-agency
    /// moves during HTML parsing do not prematurely clear `parser_form_owners`.
    pub(crate) parser_reparent_depth: u32,
    /// HTML §2.6.9 hidden cryptographic nonces (`[[CryptographicNonce]]`) stored
    /// when header-delivered CSP clears the DOM `nonce` content attribute to `""`.
    pub(crate) hidden_nonces: FxHashMap<NodeId, String>,
    /// Original `nonce` values hidden before custom-element upgrade so
    /// `customElements.define()` replays HTML §2.6.9 reactions in order:
    /// `attributeChanged(null, orig)` -> `connected` -> `attributeChanged(orig, "")`.
    pub(crate) ce_pending_nonce_hide: FxHashMap<NodeId, String>,
    /// True while parsing an HTML fragment via `parse_fragment*`.
    pub(crate) is_fragment_parse: bool,
    /// Scripts marked once by `TreeSink::mark_script_already_started` during parse.
    pub(crate) parser_script_started: FxHashSet<NodeId>,
    /// Scripts left unclosed at parser EOF (HTML §13.2.6.4.8): must remain
    /// permanently `already started` even under `createContextualFragment` or
    /// `setHTMLUnsafe({ runScripts: true })`.
    pub(crate) eof_unclosed_scripts: FxHashSet<NodeId>,
    /// Custom/form elements currently marked invalid (`setValidity`), for `:valid`/`:invalid`.
    pub(crate) custom_invalid_elements: FxHashSet<NodeId>,
    /// Per-node element-scroller offsets (scrollTop/scrollLeft mirrors,
    /// sticky v2). Truth lives HERE, not in a JsState map: NodeId slots are
    /// recycled through `free_list`, so a side table that outlives its node
    /// would hand a new node a dead offset. Slot freeing drops the entry —
    /// the offset dies with its node, exactly like a real scroll container.
    scroll_offsets: FxHashMap<NodeId, [f32; 2]>,
    /// Dense monotonic per-document CDP `backendNodeId` bidirectional table.
    /// Decoupled from generational `NodeId` slot recycling so `backendNodeId`
    /// grows +1 per inspected node and never overflows `i32` or holds V8 refs.
    pub(crate) backend_next: i32,
    pub(crate) node_to_backend: FxHashMap<NodeId, i32>,
    pub(crate) backend_to_node: FxHashMap<i32, NodeId>,
    /// Bumped on every `set_node_scroll` write. Scroll must NOT invalidate
    /// the layout caches (it is read-time paint state, like the root
    /// offset), so consumers fingerprint their caches with this instead of
    /// the tree epoch.
    scroll_gen: u64,
    /// Bumped on every allocation/free. Retained for arena-level monotonicity
    /// and orphan-subtree caches (fabricated iframe documents) — see
    /// [`DomTree::epoch`].
    epoch_gen: u64,
    /// Bumped ONLY when the connected document tree (including shadow trees of
    /// connected hosts) changes shape or pseudo-class state (:focus/:hover/
    /// :active/:target). Detached node creation (`new Image()`, URL-parsing
    /// `<a>`, off-DOM fragments) does NOT bump this stamp, so main-document
    /// layout caches stay warm across detached tracking pixels and builders.
    layout_epoch_gen: u64,
    /// Dedicated main-document layout stamp: strictly bumped ONLY when the
    /// connected main document tree (including connected shadow trees) or
    /// main-document layout state changes. Detached / iframe-only mutations
    /// never bump this stamp.
    main_doc_layout_epoch_gen: u64,
    /// Connected-document structural/topology stamp: bumps ONLY on connected
    /// link/unlink/text/slot/shadow/top-layer changes that can alter Taffy box
    /// topology even when layout-affecting CSS fields compare equal. Pure CSS
    /// pseudo-state flips (`:hover`/`:focus`/`:active`/`:target`/`:state(...)`)
    /// bump `layout_epoch_gen` without bumping `structure_epoch_gen`, allowing
    /// `SolvedGeometry` reuse whenever `layout_identity` matches.
    structure_epoch_gen: u64,
    /// Monotonic mutation counter bumped by every content-affecting write
    /// path — structural moves, attribute writes, text writes, live-value
    /// flips. Unlike `epoch_gen` (allocation/focus only, layout-cache
    /// oriented), this one exists for caches whose inputs are the document
    /// CONTENT itself, e.g. the xpath snapshot cache in diting_js.
    mutate_gen: u64,
    /// Process-unique monotonic identifier for this `DomTree` instance so
    /// host-side caches distinguish `set_dom(new_tree)` even when both trees
    /// share the same `stylesheet_epoch_gen`.
    tree_id: u64,
    /// Monotonic counter bumped whenever connected stylesheet structure or
    /// content may have changed (`<style>`/`<link>` attach, detach, attribute
    /// write, or text/child edits inside `<style>`). Normal `div`/`span`/text
    /// mutations leave this unchanged.
    pub(crate) stylesheet_epoch_gen: u64,
    /// Detached/iframe subdocument epochs: bumped on mutations outside the
    /// connected main document so main-doc updates never invalidate iframe
    /// style/layout/geometry caches and vice versa.
    pub(crate) within_epoch_gen: u64,
    pub(crate) within_structure_epoch_gen: u64,
    pub(crate) within_stylesheet_epoch_gen: u64,
    /// Exact count of live connected elements (document light tree + connected
    /// shadow trees) carrying a null-namespace `style` attribute.
    pub(crate) inline_style_count: usize,
    /// Exact count of live connected `<style>` and `<link>` elements.
    pub(crate) stylesheet_elem_count: usize,
    /// Sticky: set the first time ANY `<base>` element is allocated, never
    /// cleared. While false no `<base href>` can exist, so the document
    /// base URL is the document URL and callers skip the O(N) `base[href]`
    /// tree scan (resolving every relative URL used to pay it — O(N^2) on
    /// a Vue/Nuxt mount). Conservative by construction: once true it only
    /// means "scan", the old behaviour.
    base_ever: bool,
    /// Structural/attribute mutations since the last incremental selector
    /// match sync — see [`super::selector::MatchDirty`]. Stamped by the
    /// mutation methods themselves so no caller can forget.
    match_dirty: MatchDirty,
    /// The persisted rule-match state for
    /// [`super::selector::MatchCacheBox`] incremental syncs (#111):
    /// compiled buckets + live hit sets for one selector list, valid while
    /// every mutation carried a stamp.
    match_cache: Option<MatchCacheBox>,
    /// Isolated dirty registry for subtree-scoped incremental matching
    /// (`rule_match_sets_within_incremental`), kept separate from `match_dirty`
    /// so main-document and iframe cascades never steal each other's stamps.
    pub(crate) within_match_dirty: MatchDirty,
    /// Persisted rule-match state for one active subtree root (fabricated
    /// iframe document), boxed so documents without iframes pay only 1 pointer.
    pub(crate) within_match_cache: Option<Box<WithinMatchCache>>,
    /// The layout crate's cascade memo (opaque; see tree/caches.rs).
    style_memo: Option<Box<dyn std::any::Any>>,
    pub(crate) fast_aux: bulk_free::DomFastAux,
}

/// Persisted rule-match state for [`DomTree::rule_match_sets_within_incremental`].
pub(crate) struct WithinMatchCache {
    pub(crate) root: NodeId,
    pub(crate) root_is_detached: bool,
    pub(crate) subtree_count: usize,
    pub(crate) cached_nodes: FxHashSet<NodeId>,
    pub(crate) cache: MatchCacheBox,
    pub(crate) wide_caches: Vec<crate::selector::WithinWideCache>,
}

/// Lazy O(1) `id -> first element in tree order` map for one detached/iframe
/// subtree root, keyed by `(root, within_id_struct_gen, structure_epoch_gen)`.
pub(crate) struct WithinIdCache {
    pub(crate) root: NodeId,
    pub(crate) struct_gen: u64,
    pub(crate) main_struct_gen: u64,
    pub(crate) map: FxHashMap<String, NodeId>,
}

impl DomTreeInner {
    #[inline]
    pub(crate) fn bump_main_layout_epoch(&mut self) {
        self.layout_epoch_gen = self.layout_epoch_gen.wrapping_add(1);
        self.main_doc_layout_epoch_gen = self.main_doc_layout_epoch_gen.wrapping_add(1);
    }

    #[inline]
    pub(crate) fn has_any_match_cache(&self) -> bool {
        self.match_cache.is_some()
            || self.within_match_cache.is_some()
            || self.dirty_tracking_enabled
    }

    #[inline]
    pub(crate) fn stamp_match_dirty(&mut self, f: impl FnMut(&mut MatchDirty)) {
        dirty_bits::stamp_match_dirty_unscoped(self, f);
    }
}

mod alloc_pool;
mod bulk_free;
mod caches;
mod dirty_bits;
mod free_bitmap;
mod slots;
mod state;

mod clone;
mod fragment;
mod id_index;
mod mutate;
mod read_view;
mod shadow;
mod style_epoch;
mod text;
mod walk;
pub use alloc_pool::{POOL_ATTRS2_CAP, POOL_ATTRS3_CAP, POOL_STR32_CAP, POOL_STR64_CAP};
pub use bulk_free::AdoptedSheetIds;
pub use dirty_bits::{
    DIRTY_ALL_MASK, DIRTY_LAYOUT_DESCENDANT, DIRTY_LAYOUT_MASK, DIRTY_LAYOUT_SELF,
    DIRTY_MATCH_DESCENDANT, DIRTY_MATCH_MASK, DIRTY_MATCH_SELF, DIRTY_STYLE_DESCENDANT,
    DIRTY_STYLE_MASK, DIRTY_STYLE_SELF, DIRTY_STYLE_SUBTREE,
};
pub use fragment::{BATCH_NONE, BatchNode, BatchNodeData};
pub use read_view::DomReadView;
pub use shadow::{
    AttachShadowError, ShadowRoot, ShadowRootFlags, ShadowRootMode, is_valid_custom_element_name,
    is_valid_shadow_host_local_name,
};

impl DomTree {
    pub fn new() -> Self {
        let doc_node = Node {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            child_count: 0,
            data: NodeData::Document,
        };
        DomTree {
            inner: Rc::new(RefCell::new(DomTreeInner {
                nodes: vec![Some(doc_node)],
                live_nodes: 1,
                generations: vec![0],
                attr_revs: vec![0],
                dirty_bits: vec![0],
                dirty_tracking_enabled: false,
                free_list: free_bitmap::FreeSlotBitmap::new(),
                document: NodeId(0),
                id_index: HashMap::new(),
                dup_ids: HashSet::new(),
                id_index_complete: true,
                within_id_struct_gen: 0,
                within_id_cache: None,
                exact_attr_cache: None,
                named_doc_item_nodes: FxHashSet::default(),
                xml_doc_cache: std::cell::Cell::new(None),
                connected_shadow_cache: std::cell::Cell::new(None),
                subtree_shadow_cache: std::cell::Cell::new([None, None]),
                shadow_roots: FxHashMap::default(),
                shadow_root_flags: FxHashMap::default(),
                manual_slot_assignments: FxHashMap::default(),
                shadow_roots_by_host: FxHashMap::default(),
                shadow_adopted_sheets: FxHashMap::default(),
                doc_adopted_sheets: FxHashMap::default(),
                template_hosts_by_contents: FxHashMap::default(),
                subdoc_roots: FxHashSet::default(),
                quirks: false,
                scripting_enabled: true,
                focused_node: None,
                hovered_node: None,
                active_node: None,
                active_control: None,
                active_self_only: false,
                css_target: String::new(),
                selection: None,
                open_popovers: FxHashSet::default(),
                open_picker: None,
                cdata_nodes: FxHashSet::default(),
                tool_forms: FxHashSet::default(),
                tool_submits: FxHashSet::default(),
                defined_custom_elements: FxHashSet::default(),
                custom_states: FxHashMap::default(),
                form_associated_elements: FxHashSet::default(),
                parser_form_owners: FxHashMap::default(),
                parser_form_by_form: FxHashMap::default(),
                parser_reparent_depth: 0,
                hidden_nonces: FxHashMap::default(),
                ce_pending_nonce_hide: FxHashMap::default(),
                is_fragment_parse: false,
                parser_script_started: FxHashSet::default(),
                eof_unclosed_scripts: FxHashSet::default(),
                custom_invalid_elements: FxHashSet::default(),
                scroll_offsets: FxHashMap::default(),
                backend_next: 1,
                node_to_backend: FxHashMap::default(),
                backend_to_node: FxHashMap::default(),
                scroll_gen: 0,
                epoch_gen: 0,
                layout_epoch_gen: 0,
                main_doc_layout_epoch_gen: 0,
                structure_epoch_gen: 0,
                mutate_gen: 0,
                tree_id: NEXT_DOM_TREE_ID.fetch_add(1, Ordering::Relaxed),
                stylesheet_epoch_gen: 0,
                within_epoch_gen: 0,
                within_structure_epoch_gen: 0,
                within_stylesheet_epoch_gen: 0,
                inline_style_count: 0,
                stylesheet_elem_count: 0,
                base_ever: false,
                match_dirty: MatchDirty::default(),
                match_cache: None,
                within_match_dirty: MatchDirty::default(),
                within_match_cache: None,
                style_memo: None,
                fast_aux: bulk_free::DomFastAux::default(),
            })),
        }
    }

    pub fn document(&self) -> NodeId {
        self.inner.borrow().document
    }

    pub fn is_cdata(&self, id: NodeId) -> bool {
        self.inner.borrow().cdata_nodes.contains(&id)
    }

    pub fn mark_cdata(&self, id: NodeId) {
        self.inner.borrow_mut().cdata_nodes.insert(id);
    }

    pub fn set_parser_form_owner(&self, target: NodeId, form: NodeId) {
        let mut inner = self.inner.borrow_mut();
        if let Some(prev_form) = inner.parser_form_owners.insert(target, form) {
            if prev_form != form {
                if let Some(vec) = inner.parser_form_by_form.get_mut(&prev_form) {
                    vec.retain(|&c| c != target);
                    if vec.is_empty() {
                        inner.parser_form_by_form.remove(&prev_form);
                    }
                }
            } else {
                return;
            }
        }
        inner
            .parser_form_by_form
            .entry(form)
            .or_default()
            .push(target);
    }

    pub(crate) fn inc_parser_reparent(&self) {
        self.inner.borrow_mut().parser_reparent_depth += 1;
    }

    pub(crate) fn dec_parser_reparent(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.parser_reparent_depth = inner.parser_reparent_depth.saturating_sub(1);
    }

    pub fn parser_form_owner(&self, target: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let &form = inner.parser_form_owners.get(&target)?;
        if inner.generations.get(form.index()).copied() != Some(form.generation())
            || inner
                .nodes
                .get(form.index())
                .and_then(Option::as_ref)
                .is_none()
        {
            return None;
        }
        if Self::root_of_inner(&inner, target) == Self::root_of_inner(&inner, form) {
            Some(form)
        } else {
            None
        }
    }

    pub(crate) fn root_of_inner(inner: &DomTreeInner, mut id: NodeId) -> NodeId {
        for _ in 0..16_384 {
            match inner
                .nodes
                .get(id.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.parent)
            {
                Some(p) => id = p,
                None => break,
            }
        }
        id
    }

    pub fn same_home_subtree(&self, a: NodeId, b: NodeId) -> bool {
        let inner = self.inner.borrow();
        Self::root_of_inner(&inner, a) == Self::root_of_inner(&inner, b)
    }

    pub fn hidden_nonce(&self, id: NodeId) -> Option<String> {
        self.inner.borrow().hidden_nonces.get(&id).cloned()
    }

    pub fn set_hidden_nonce(&self, id: NodeId, nonce: String) {
        self.inner.borrow_mut().hidden_nonces.insert(id, nonce);
    }

    /// Effective cryptographic nonce for CSP checks: prefers a non-empty
    /// content attribute and falls back to `hidden_nonces` after HTML §2.6.9
    /// nonce hiding has emptied the DOM attribute.
    pub fn effective_nonce(&self, id: NodeId) -> Option<String> {
        self.with_node(id, |n| {
            n.get_attribute("nonce")
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .flatten()
        .or_else(|| self.hidden_nonce(id))
    }

    /// HTML §2.6.9 cryptographic nonce hiding: move a non-empty `nonce` content
    /// attribute into `hidden_nonces` and clear the DOM attribute to `""` so CSS
    /// selectors (`[nonce=abc]`), `getAttribute('nonce')`, and `cloneNode()` observe
    /// the emptied attribute while `.nonce` / CSP checks retain the original nonce.
    pub fn hide_nonce_if_present(&self, id: NodeId) {
        let info = self
            .with_node(id, |n| {
                let is_ce = n
                    .as_element()
                    .is_some_and(|e| e.local.as_str().contains('-'));
                n.get_attribute("nonce").map(|v| (v.to_string(), is_ce))
            })
            .flatten();
        if let Some((val, is_ce)) = info.filter(|(s, _)| !s.is_empty()) {
            {
                let mut inner = self.inner.borrow_mut();
                if is_ce {
                    inner.ce_pending_nonce_hide.insert(id, val.clone());
                }
                inner.hidden_nonces.insert(id, val);
            }
            let _ = self.set_attribute_fast(id, "nonce", "", false, false);
        }
    }

    pub fn take_ce_pending_nonce_hide(&self, id: NodeId) -> Option<String> {
        self.inner.borrow_mut().ce_pending_nonce_hide.remove(&id)
    }

    pub fn set_fragment_parse(&self, is_fragment: bool) {
        self.inner.borrow_mut().is_fragment_parse = is_fragment;
    }

    pub fn mark_script_already_started(&self, id: NodeId) {
        let mut inner = self.inner.borrow_mut();
        if inner.is_fragment_parse {
            if !inner.parser_script_started.insert(id) {
                inner.eof_unclosed_scripts.insert(id);
            }
        } else {
            inner.eof_unclosed_scripts.insert(id);
        }
    }

    pub fn is_eof_unclosed_script(&self, id: NodeId) -> bool {
        self.inner.borrow().eof_unclosed_scripts.contains(&id)
    }

    pub fn mark_eof_unclosed_script(&self, id: NodeId) {
        self.inner.borrow_mut().eof_unclosed_scripts.insert(id);
    }

    // Document generation stamp: bumps on every allocation/free — and on
    // focus/hover/active flips (tree/state.rs; style-carrying caches re-key
    // on it alone) — so a layout cache keyed to it invalidates when the tree
    // mutates. Not a mutation counter: attribute writes don't bump.
    // A monotonic counter, never a packing of (len, free): the packed form
    // collided whenever free_list crossed a 256 boundary without an
    // allocation (nodes.len() is unchanged by pure removals), handing
    // epoch-keyed caches the same stamp for a mutated tree (#124).
    pub fn epoch(&self) -> u64 {
        self.inner.borrow().epoch_gen
    }

    /// Connected-document layout stamp: bumps on structural links/unlinks and
    /// shadow attachments that touch the connected document tree, plus
    /// document pseudo-states (:focus/:hover/:active/:target). Detached node
    /// allocations (`new Image()`, off-DOM builders) leave this unchanged.
    pub fn layout_epoch(&self) -> u64 {
        self.inner.borrow().layout_epoch_gen
    }

    /// Dedicated main-document layout stamp: bumps strictly when connected
    /// main-document DOM/state changes; detached and iframe-only mutations
    /// leave it unchanged so main-document layout caches stay warm.
    pub fn main_doc_layout_epoch(&self) -> u64 {
        self.inner.borrow().main_doc_layout_epoch_gen
    }

    /// Connected-document structural/topology stamp (subset of [`Self::layout_epoch`]):
    /// bumps on tree links/unlinks, text edits, slot/shadow mutations, and modal/popover
    /// top-layer toggles, but NOT on pure pseudo-state flips (`:hover`, `:focus`,
    /// `:active`, `:target`, `:state(...)`). Keys geometry-solve reuse alongside
    /// `layout_identity`.
    pub fn structure_epoch(&self) -> u64 {
        self.inner.borrow().structure_epoch_gen
    }

    pub fn within_epoch(&self) -> u64 {
        self.inner.borrow().within_epoch_gen
    }

    pub fn within_structure_epoch(&self) -> u64 {
        self.inner.borrow().within_structure_epoch_gen
    }

    pub fn within_stylesheet_epoch(&self) -> u64 {
        self.inner.borrow().within_stylesheet_epoch_gen
    }

    /// Monotonic shadow-root topology epoch: bumps ONLY when a shadow root is
    /// attached/cloned/freed or when a shadow host (or a subtree containing a
    /// shadow host) is inserted, detached, moved, or spliced. Ordinary DOM
    /// insertions/removals of shadow-free elements and text nodes leave it
    /// unchanged.
    #[inline]
    pub fn shadow_topology_epoch(&self) -> u64 {
        self.inner.borrow().fast_aux.shadow_topology_epoch_gen
    }

    #[inline]
    pub fn attr_rev(&self, id: NodeId) -> u32 {
        let inner = self.inner.borrow();
        if inner.generations.get(id.index()).copied() != Some(id.generation()) {
            return 0;
        }
        inner.attr_revs.get(id.index()).copied().unwrap_or(0)
    }

    /// Process-unique identifier of this `DomTree` instance.
    pub fn tree_id(&self) -> u64 {
        self.inner.borrow().tree_id
    }

    /// Assign or return a dense monotonic `i32` CDP `backendNodeId` for `id`,
    /// advancing the counter to at least `min_next.max(1)`. Returns `None` if
    /// `id` is dead/unknown.
    pub fn ensure_backend_id(&self, id: NodeId, min_next: i32) -> Option<i32> {
        let mut inner = self.inner.borrow_mut();
        if inner.generations.get(id.index()).copied() != Some(id.generation())
            || inner
                .nodes
                .get(id.index())
                .and_then(Option::as_ref)
                .is_none()
        {
            return None;
        }
        if min_next > inner.backend_next {
            inner.backend_next = min_next;
        }
        if let Some(&bid) = inner.node_to_backend.get(&id) {
            return Some(bid);
        }
        let bid = inner.backend_next.max(1);
        inner.backend_next = bid.saturating_add(1);
        inner.node_to_backend.insert(id, bid);
        inner.backend_to_node.insert(bid, id);
        Some(bid)
    }

    /// Look up the live `NodeId` associated with CDP `backendNodeId`.
    pub fn node_by_backend_id(&self, backend_id: i32) -> Option<NodeId> {
        if backend_id <= 0 {
            return None;
        }
        let inner = self.inner.borrow();
        let &id = inner.backend_to_node.get(&backend_id)?;
        if inner.generations.get(id.index()).copied() != Some(id.generation())
            || inner
                .nodes
                .get(id.index())
                .and_then(Option::as_ref)
                .is_none()
        {
            return None;
        }
        Some(id)
    }

    /// Clear backend ID mappings (e.g. after `document.open()` replaces the
    /// document in-place) while keeping `backend_next` monotonically advancing.
    pub fn reset_backend_ids(&self, min_next: i32) {
        let mut inner = self.inner.borrow_mut();
        inner.node_to_backend.clear();
        inner.backend_to_node.clear();
        if min_next > inner.backend_next {
            inner.backend_next = min_next;
        }
    }

    /// Connected-document stylesheet epoch: bumps whenever a `<style>` or
    /// `<link>` element (or subtree containing one) is attached/detached in the
    /// connected tree (including shadow roots), any attribute on a connected
    /// `<style>`/`<link>` changes, or text/children inside a connected `<style>`
    /// change. Normal `div`/`span`/text edits leave this unchanged.
    pub fn stylesheet_epoch(&self) -> u64 {
        self.inner.borrow().stylesheet_epoch_gen
    }

    /// True iff any connected element (in the document light tree or any
    /// connected shadow tree) currently has a null-namespace `style` attribute.
    /// O(1) maintained counter — replaces full-tree `[style]` scans.
    pub fn has_inline_style(&self) -> bool {
        self.inner.borrow().inline_style_count > 0
    }

    /// Exact count of connected elements with a null-namespace `style` attribute.
    pub fn inline_style_count(&self) -> usize {
        self.inner.borrow().inline_style_count
    }

    pub fn stylesheet_elem_count(&self) -> usize {
        self.inner.borrow().stylesheet_elem_count
    }

    pub fn has_shadow_roots(&self) -> bool {
        !self.inner.borrow().shadow_roots.is_empty()
    }

    /// True when at least one shadow root is hosted on an element connected
    /// to the main document (ignoring shadow roots inside orphan/iframe
    /// subtrees). O(1) cached per `structure_epoch_gen`.
    pub fn has_connected_shadow_roots(&self) -> bool {
        let inner = self.inner.borrow();
        if inner.shadow_roots.is_empty() {
            return false;
        }
        let sgen = inner.structure_epoch_gen;
        if let Some((cached_gen, cached_val)) = inner.connected_shadow_cache.get()
            && cached_gen == sgen
        {
            return cached_val;
        }
        let val = shadow::sac_subtree_has_shadow_roots(&inner, inner.document);
        inner.connected_shadow_cache.set(Some((sgen, val)));
        val
    }

    pub fn set_subdoc_root(&self, node: NodeId, active: bool) {
        let mut inner = self.inner.borrow_mut();
        if active {
            if inner.subdoc_roots.insert(node) {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
                inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
                if Self::is_connected_inner(&inner, node) {
                    dirty_bits::stamp_match_dirty_scoped(&mut inner, true, |d| d.set_full());
                } else {
                    dirty_bits::stamp_match_dirty_scoped(&mut inner, false, |d| d.set_full());
                }
                dirty_bits::mark_dirty_inner(
                    &mut inner,
                    node,
                    DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF,
                );
            }
        } else {
            let removed = inner.subdoc_roots.remove(&node);
            inner.doc_adopted_sheets.remove(&node);
            if inner
                .within_id_cache
                .as_ref()
                .is_some_and(|c| c.root == node)
            {
                inner.within_id_cache = None;
            }
            if inner
                .within_match_cache
                .as_ref()
                .is_some_and(|c| c.root == node)
            {
                inner.within_match_cache = None;
                inner.within_match_dirty.clear();
            } else if removed {
                let conn = Self::is_connected_inner(&inner, node);
                dirty_bits::stamp_match_dirty_scoped(&mut inner, conn, |d| d.set_full());
            }
            if removed {
                dirty_bits::mark_dirty_inner(
                    &mut inner,
                    node,
                    DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF,
                );
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
                inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
            }
        }
    }

    #[inline]
    pub fn is_subdoc_root(&self, node: NodeId) -> bool {
        let inner = self.inner.borrow();
        !inner.subdoc_roots.is_empty() && inner.subdoc_roots.contains(&node)
    }

    #[inline(always)]
    pub(crate) fn is_connected_inner(inner: &DomTreeInner, node: NodeId) -> bool {
        alloc_pool::is_connected_cached(inner, node)
    }

    /// True iff `node` reaches `self.document()` through parent and
    /// shadow-root-to-host edges (WHATWG "connected").
    pub fn is_connected(&self, node: NodeId) -> bool {
        let inner = self.inner.borrow();
        Self::is_connected_inner(&inner, node)
    }

    // Content-mutation stamp: bumps on structural moves, attribute writes,
    // text writes and live-value flips — everything a content-derived cache
    // (xpath snapshot) keys on. Focus/hover flips intentionally do NOT bump
    // it: pseudo-class state is not document content.
    pub fn mutation_epoch(&self) -> u64 {
        self.inner.borrow().mutate_gen
    }

    /// False only while no `<base>` element has ever been allocated in this
    /// tree (see `base_ever`): the fast negative for `<base href>` lookups.
    pub fn may_have_base(&self) -> bool {
        self.inner.borrow().base_ever
    }

    pub fn set_quirks(&self, quirks: bool) {
        let mut inner = self.inner.borrow_mut();
        let changed = inner.quirks != quirks;
        inner.quirks = quirks;
        // The match buckets were (or will be) compiled under one quirks
        // spelling; a flip needs a rebuild.
        inner.match_dirty.full = true;
        inner.within_match_dirty.full = true;
        let doc = inner.document;
        dirty_bits::mark_dirty_inner(&mut inner, doc, DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE);
        if changed {
            inner.bump_main_layout_epoch();
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        }
    }

    pub fn is_quirks(&self) -> bool {
        self.inner.borrow().quirks
    }

    // Number of node slots (live plus freed). A well-formed subtree has at
    // most this many nodes, so it is a safe ceiling for iterative walkers
    // that need a cycle backstop.
    pub fn node_slot_count(&self) -> usize {
        self.inner.borrow().nodes.len()
    }

    pub(crate) fn borrow_inner(&self) -> std::cell::Ref<'_, DomTreeInner> {
        self.inner.borrow()
    }

    /// Fast allocation for a brand-new empty HTML-namespace element (`createElement`).
    #[inline]
    pub fn new_plain_html_element(&self, local: LocalName, is_base: bool) -> NodeId {
        let mut inner = self.inner.borrow_mut();
        if is_base {
            inner.base_ever = true;
        }
        let id = Self::alloc_and_insert_node(
            &mut inner,
            Node {
                parent: None,
                first_child: None,
                last_child: None,
                prev_sibling: None,
                next_sibling: None,
                child_count: 0,
                data: NodeData::Element {
                    name: QualName::new(None, diting_html5ever::ns!(html), local),
                    attrs: Vec::new(),
                    template_contents: None,
                    mathml_annotation_xml_integration_point: false,
                    live_value: None,
                    live_checked: None,
                    live_indeterminate: false,
                },
            },
        );
        inner.live_nodes += 1;
        inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        id
    }

    #[inline(always)]
    fn alloc_and_insert_node(inner: &mut DomTreeInner, node: Node) -> NodeId {
        if let Some(slot) = inner.free_list.pop() {
            let s = slot as usize;
            dirty_bits::clear_slot(inner, s);
            inner.nodes[s] = Some(node);
            NodeId::from_slot(slot, inner.generations[s])
        } else {
            let idx = inner.nodes.len();
            inner.nodes.push(Some(node));
            let gen_val = if idx < inner.generations.len() {
                inner.generations[idx]
            } else {
                inner.generations.push(0);
                0
            };
            inner.attr_revs.push(0);
            if inner.dirty_bits.len() == idx {
                inner.dirty_bits.push(0);
            } else if idx >= inner.dirty_bits.len() {
                inner.dirty_bits.resize(idx + 1, 0);
            }
            NodeId::from_slot(idx as u32, gen_val)
        }
    }

    pub fn new_node(&self, data: NodeData) -> NodeId {
        let mut inner = self.inner.borrow_mut();
        let has_attrs = if let NodeData::Element {
            ref name,
            ref attrs,
            ..
        } = data
        {
            if name.local == diting_html5ever::local_name!("base") {
                inner.base_ever = true;
            }
            !attrs.is_empty()
        } else {
            false
        };
        let id = Self::alloc_and_insert_node(
            &mut inner,
            Node {
                parent: None,
                first_child: None,
                last_child: None,
                prev_sibling: None,
                next_sibling: None,
                child_count: 0,
                data,
            },
        );
        if has_attrs {
            id_index::register_new_node_attrs_cold(&mut inner, id);
        }
        inner.live_nodes += 1;
        inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        id
    }

    pub fn get_node(&self, id: NodeId) -> Option<Node> {
        let inner = self.inner.borrow();
        if inner.generations.get(id.index()).copied() != Some(id.generation()) {
            return None;
        }
        inner.nodes.get(id.index())?.clone()
    }

    pub fn with_node<F, R>(&self, id: NodeId, f: F) -> Option<R>
    where
        F: FnOnce(&Node) -> R,
    {
        let inner = self.inner.borrow();
        if inner.generations.get(id.index()).copied() != Some(id.generation()) {
            return None;
        }
        inner.nodes.get(id.index())?.as_ref().map(f)
    }

    pub fn with_node_mut<F, R>(&self, id: NodeId, f: F) -> Option<R>
    where
        F: FnOnce(&mut Node) -> R,
    {
        let mut inner = self.inner.borrow_mut();
        if inner.generations.get(id.index()).copied() != Some(id.generation()) {
            return None;
        }
        let track_id = inner.id_index_complete || inner.within_id_cache.is_some();
        let check_input_digest = |node: &Node| -> Option<(Option<bool>, bool, u64)> {
            let NodeData::Element {
                name,
                attrs,
                live_value,
                live_checked,
                live_indeterminate,
                ..
            } = &node.data
            else {
                return None;
            };
            if !name.local.as_str().eq_ignore_ascii_case("input") {
                return None;
            }
            let is_check_or_radio = attrs.iter().any(|a| {
                a.name.ns.is_empty()
                    && a.name.local.as_str().eq_ignore_ascii_case("type")
                    && (a.value.eq_ignore_ascii_case("checkbox")
                        || a.value.eq_ignore_ascii_case("radio"))
            });
            if !is_check_or_radio {
                return None;
            }
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            attrs.len().hash(&mut h);
            for a in attrs {
                a.name.ns.as_str().hash(&mut h);
                a.name.local.as_str().hash(&mut h);
                a.value.hash(&mut h);
            }
            live_value.hash(&mut h);
            Some((*live_checked, *live_indeterminate, h.finish()))
        };
        let snap = |node: &Node| {
            let id_hash = track_id
                .then(|| node.get_attribute_ns("", "id").map(id_index::fnv1a_64))
                .flatten();
            let text_ne = match &node.data {
                NodeData::Text { contents } => Some(!contents.is_empty()),
                _ => None,
            };
            (
                style_epoch::node_has_inline_style(node),
                style_epoch::is_stylesheet_element(node),
                text_ne,
                id_hash,
                check_input_digest(node),
                node.parent,
            )
        };
        let (was_style_attr, was_ss_elem, was_text_ne, was_id_hash, was_check_digest, was_parent) =
            snap(inner.nodes.get(id.index())?.as_ref()?);
        let exact_before = id_index::exact_attr_hash_before(&inner, id);
        let out = inner.nodes.get_mut(id.index())?.as_mut().map(f)?;
        let (now_style_attr, now_ss_elem, now_text_ne, now_id_hash, now_check_digest, now_parent) =
            snap(inner.nodes.get(id.index())?.as_ref()?);
        let (was_text, now_text) = (was_text_ne.is_some(), now_text_ne.is_some());
        if was_parent != now_parent {
            inner.fast_aux.bump_link_topo();
            if !inner.shadow_roots.is_empty() {
                shadow::on_shadow_anc_node_moved(&mut inner, id);
            }
        }
        let pure_check_toggle = matches!(
            (was_check_digest, now_check_digest),
            (Some((_, _, wh)), Some((_, _, nh))) if wh == nh
        );
        if !pure_check_toggle {
            id_index::on_node_mut_done(&mut inner, id, exact_before);
        }
        if !pure_check_toggle && let Some(rev) = inner.attr_revs.get_mut(id.index()) {
            *rev = rev.wrapping_add(1);
        }
        if was_id_hash != now_id_hash {
            if inner.id_index_complete {
                inner.id_index_complete = false;
            }
            inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
        }
        let style_attr_changed = was_style_attr != now_style_attr;
        let ss_elem_touched = was_ss_elem || now_ss_elem;
        let text_may_affect_style = (was_text || now_text) && inner.stylesheet_elem_count > 0;
        let has_subdocs = !inner.subdoc_roots.is_empty() || inner.within_match_cache.is_some();
        dirty_bits::mark_node_mut_dirty_inner(
            &mut inner,
            id,
            pure_check_toggle,
            was_text_ne,
            now_text_ne,
        );
        if style_attr_changed || ss_elem_touched || text_may_affect_style || has_subdocs {
            let anc = style_epoch::ancestor_info_inner(&inner, id);
            if anc.connected {
                if !was_style_attr && now_style_attr {
                    inner.inline_style_count += 1;
                } else if was_style_attr && !now_style_attr {
                    inner.inline_style_count = inner.inline_style_count.saturating_sub(1);
                }
                if !was_ss_elem && now_ss_elem {
                    inner.stylesheet_elem_count += 1;
                } else if was_ss_elem && !now_ss_elem {
                    inner.stylesheet_elem_count = inner.stylesheet_elem_count.saturating_sub(1);
                }
                if ss_elem_touched || ((was_text || now_text) && anc.inside_style) {
                    inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
                }
            } else {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                if was_text || now_text {
                    inner.within_structure_epoch_gen =
                        inner.within_structure_epoch_gen.wrapping_add(1);
                }
                if ss_elem_touched || ((was_text || now_text) && anc.inside_style) {
                    inner.within_stylesheet_epoch_gen =
                        inner.within_stylesheet_epoch_gen.wrapping_add(1);
                }
            }
        } else if !Self::is_connected_inner(&inner, id) {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            if was_text || now_text {
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            }
        }
        Some(out)
    }

    pub fn child_count(&self, id: NodeId) -> u32 {
        self.with_node(id, |n| n.child_count).unwrap_or(0)
    }

    pub fn len(&self) -> usize {
        self.inner.borrow().live_nodes
    }

    pub fn shadow_root_count(&self) -> usize {
        self.inner.borrow().shadow_roots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() <= 1
    }

    pub fn read_view(&self) -> DomReadView<'_> {
        DomReadView(self.inner.borrow())
    }

    /// Drop persisted cascade and selector-match caches so an idle document
    /// does not retain compiled selector buckets, rule hit sets, or per-node
    /// style memos between commands. Also compacts trailing freed arena slots
    /// while preserving monotonic `generations` for ABA safety.
    pub fn clear_idle_caches(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.style_memo = None;
        inner.match_cache = None;
        inner.match_dirty.clear();
        inner.within_match_cache = None;
        inner.within_match_dirty.clear();
        inner.within_id_cache = None;
        Self::compact_trailing_none_slots(&mut inner, true);
    }
}

impl Default for DomTree {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn clear_idle_caches_drops_style_memo_and_match_cache_and_rebuilds_identically() {
        let tree = crate::parse_html("<div class=\"card\"><span>hi</span></div>");
        tree.set_style_memo(Box::new(123u32));
        let before = tree.rule_match_sets_incremental(&["div.card", "span"], 1);
        assert!(tree.inner.borrow().style_memo.is_some());
        assert!(tree.inner.borrow().match_cache.is_some());

        tree.clear_idle_caches();
        assert!(tree.inner.borrow().style_memo.is_none());
        assert!(tree.inner.borrow().match_cache.is_none());

        let after = tree.rule_match_sets_incremental(&["div.card", "span"], 1);
        assert_eq!(before.hits, after.hits);
        assert!(tree.inner.borrow().match_cache.is_some());
    }

    #[test]
    fn trailing_none_compaction_shrinks_arena_and_preserves_aba_generations() {
        use super::{BATCH_NONE, BatchNode, BatchNodeData, DomTree};
        use diting_html5ever::LocalName;

        let tree = DomTree::new();
        let doc = tree.document();
        let ul = tree.new_plain_html_element(LocalName::from("ul"), false);
        tree.append_child(doc, ul);

        // Allocate 600 detached elements at the tail of the arena, then bulk-free them.
        let mut old_ids = Vec::with_capacity(600);
        for _ in 0..600 {
            old_ids.push(tree.new_plain_html_element(LocalName::from("li"), false));
        }
        let peak_slots = tree.node_slot_count();
        assert!(peak_slots >= 602);
        let stale_tail = *old_ids.last().unwrap();
        let stale_mid = old_ids[300];
        assert!(tree.get_node(stale_tail).is_some());

        assert!(tree.free_detached_subtrees_bulk(&old_ids));
        // Post-bulk-free compaction immediately truncates the 600 trailing None slots.
        assert_eq!(tree.node_slot_count(), 2);
        assert!(tree.get_node(stale_tail).is_none());
        assert!(tree.get_node(stale_mid).is_none());

        // clear_idle_caches shrinks backing capacity too.
        tree.clear_idle_caches();
        assert!(tree.inner.borrow().nodes.capacity() <= 128);
        assert!(tree.inner.borrow().generations.len() >= peak_slots);

        // Regrow across all 600 slots via both single-node and batch materialization:
        // every stale NodeId MUST remain dead (generation strictly incremented!).
        let single_new = tree.new_plain_html_element(LocalName::from("span"), false);
        assert_eq!(single_new.index(), old_ids[0].index());
        assert_ne!(single_new.generation(), old_ids[0].generation());
        assert!(tree.get_node(old_ids[0]).is_none());
        assert!(tree.get_node(single_new).is_some());

        let mut batch: Vec<BatchNode> = (0..600)
            .map(|i| BatchNode {
                parent: BATCH_NONE,
                first_child: BATCH_NONE,
                last_child: BATCH_NONE,
                prev_sibling: if i == 0 { BATCH_NONE } else { (i - 1) as u32 },
                next_sibling: if i == 599 { BATCH_NONE } else { (i + 1) as u32 },
                child_count: 0,
                data: BatchNodeData::HtmlElement {
                    local: LocalName::from("li"),
                    attrs: Vec::new(),
                },
            })
            .collect();
        let mut new_ids = Vec::new();
        let mut top_roots = Vec::new();
        assert!(tree.materialize_and_replace_children_fast(
            ul,
            &mut batch,
            &mut new_ids,
            &mut top_roots,
            0,
            false,
            false,
            true,
            Some((0, 0, false)),
        ));
        assert_eq!(new_ids.len(), 600);
        // Every single old ID from the compacted tail must STILL read as dead!
        for &old in &old_ids {
            assert!(
                tree.get_node(old).is_none(),
                "stale NodeId {old} aliased a regrown slot after compaction!"
            );
        }
        assert!(tree.get_node(stale_tail).is_none());
        assert!(tree.get_node(stale_mid).is_none());
        // And every new ID must be live with bumped generation.
        for &nid in &new_ids {
            assert!(tree.get_node(nid).is_some());
        }
    }

    #[test]
    fn backend_node_ids_stay_dense_across_hundreds_of_slot_recycles() {
        let tree = crate::parse_html("<html><body></body></html>");
        let body = tree.query_selector("body").unwrap().unwrap();
        let mut last_bid = 0i32;
        for _ in 0..200 {
            let n = tree.new_node(crate::NodeData::Comment {
                contents: "div".into(),
            });
            tree.append_child(body, n);
            let bid = tree.ensure_backend_id(n, 1).unwrap();
            assert!(bid > last_bid);
            assert_eq!(tree.node_by_backend_id(bid), Some(n));
            last_bid = bid;
            tree.remove(n);
            assert_eq!(tree.node_by_backend_id(bid), None);
        }
        assert_eq!(last_bid, 200);
        tree.reset_backend_ids(last_bid + 1);
        let fresh = tree.new_node(crate::NodeData::Comment {
            contents: "span".into(),
        });
        assert_eq!(tree.ensure_backend_id(fresh, 1), Some(201));
    }

    #[test]
    fn main_doc_layout_epoch_isolates_detached_and_iframe_mutations() {
        use diting_html5ever::{LocalName, QualName, ns};

        let tree = crate::parse_html(
            "<!doctype html><html><body><div id='main'><p>hello</p></div></body></html>",
        );
        let main_div = tree.query_selector("#main").unwrap().unwrap();

        // Build a detached iframe-like document subtree.
        let mk_el = |tag: &str| {
            tree.new_node(crate::NodeData::Element {
                name: QualName::new(None, ns!(html), LocalName::from(tag)),
                attrs: Vec::new(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            })
        };
        let iframe_html = mk_el("html");
        let iframe_body = mk_el("body");
        let iframe_card = mk_el("div");
        tree.append_child(iframe_html, iframe_body);
        tree.append_child(iframe_body, iframe_card);

        let main_ep0 = tree.main_doc_layout_epoch();
        let within_ep0 = tree.within_epoch();

        // Detached/iframe-only mutations must NOT bump main_doc_layout_epoch.
        let child = mk_el("span");
        let text = tree.new_node(crate::NodeData::Text {
            contents: "v1".into(),
        });
        tree.append_child(iframe_card, child);
        tree.append_child(child, text);
        tree.set_attribute_noted(child, "id", "iframe-route");
        tree.set_attribute_noted(child, "class", "active");
        tree.with_node_mut(child, |n| n.remove_attribute_ns("", "class"));
        tree.note_attr_change(child, "class", Some("active"), None);
        tree.with_node_mut(text, |n| {
            if let crate::NodeData::Text { contents } = &mut n.data {
                *contents = "v2".into();
            }
        });
        tree.note_text_change(text);
        tree.set_hovered_node(Some(child));
        tree.set_active_node(Some(child));
        tree.set_focused_node(Some(child));
        tree.set_css_target("iframe-route");
        tree.remove_child(child);

        assert_eq!(
            tree.main_doc_layout_epoch(),
            main_ep0,
            "detached/iframe mutations must not invalidate main_doc_layout_epoch"
        );
        assert!(
            tree.within_epoch() > within_ep0,
            "detached/iframe mutations must still advance within_epoch"
        );

        // Connected main-doc mutations MUST bump main_doc_layout_epoch.
        tree.set_hovered_node(Some(main_div));
        let main_ep1 = tree.main_doc_layout_epoch();
        assert!(main_ep1 > main_ep0);

        tree.set_css_target("main");
        let main_ep2 = tree.main_doc_layout_epoch();
        assert!(main_ep2 > main_ep1);

        tree.set_quirks(true);
        let main_ep3 = tree.main_doc_layout_epoch();
        assert!(main_ep3 > main_ep2);

        // Connecting a detached node into the main document MUST bump main_doc_layout_epoch.
        tree.append_child(main_div, child);
        let main_ep4 = tree.main_doc_layout_epoch();
        assert!(main_ep4 > main_ep3);
    }
}
