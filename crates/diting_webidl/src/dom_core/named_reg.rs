//! Window/document named-access registry — the single owner of which
//! elements bear which names (Phase 1 of the three-migration roadmap).
//!
//! Chrome 158 truth (tools/webplatform/chrome/namedaccess-truth-158.json):
//! - window named: any element's non-empty id, plus a non-empty name on
//!   form/iframe/embed/object/img. Purely numeric names never register.
//! - document named: a non-empty name on embed/form/img/object only — no
//!   iframe, never id alone.
//! - shadow-tree elements are excluded from BOTH registries even when the
//!   host is connected; document-order connectivity (plain parent chain
//!   reaching the Document, no host jumping) is the membership test.
//! - multi-match resolution is a LIVE HTMLCollection in tree order; single
//!   match is the element, except an iframe matched via its NAME unboxes
//!   to the contentWindow WindowProxy (id-matches stay elements).
//!
//! The registry maintains the invariant that members are exactly the
//! document-order-connected bearers: mutation ops unregister the moving/
//! removed subtree before the mutation and register it after, so moves,
//! reparenting into shadow trees, and detachment all fall out of the
//! remove+insert pair. Attribute writes re-register the element when
//! id/name changes. The delta of names that appeared or fully drained
//! rides back to JS, which installs/uninstalls the resolution getters —
//! the registry itself never crosses the bridge per access.

use std::collections::{HashMap, HashSet};

use diting_dom::diting_html5ever;
use diting_dom::tree::NodeId;
use diting_dom::{DomTree, NodeData};

/// Registry state for one document. Ordered per name by registration
/// sequence; lookup re-sorts matches into tree order (matches are few and
/// lookups rare next to mutations, so sort-on-read beats maintain-on-write).
#[derive(Default)]
pub(crate) struct NamedRegistry {
    window: HashMap<String, Vec<NodeId>>,
    document: HashMap<String, Vec<NodeId>>,
    /// Reverse index for O(1) removal: nid -> (window names, document names).
    by_nid: HashMap<NodeId, (Vec<String>, Vec<String>)>,
    primed: bool,
}

/// Every name whose membership changed in either registry — appear, drain,
/// or a count shift. The JS side re-queries resolution per touched name and
/// re-installs/re-stamps accordingly; a flat touched list is the smallest
/// model that stays correct through count changes (multi-match becoming
/// single re-stamps the document prop from collection to element).
#[derive(Default)]
pub(crate) struct NamedDelta {
    pub touched: Vec<String>,
}

impl NamedDelta {
    pub(crate) fn touch(&mut self, name: &str) {
        if !self.touched.iter().any(|n| n == name) {
            self.touched.push(name.to_string());
        }
    }

    pub(crate) fn merge(&mut self, other: NamedDelta) {
        for n in other.touched {
            self.touch(&n);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.touched.is_empty()
    }
}

const WINDOW_NAME_TAGS: &[&str] = &["form", "iframe", "embed", "object", "img"];
// Document-side tags: embed/form/iframe/img/object carry their name onto
// the document (HTML supported property names; issue #16 probe). The
// doc-named-tags truth probe reads iframe as absent because its `=== el`
// comparison fails against the unboxed WindowProxy — the element IS
// registered, resolution just never returns it for the name path.
const DOCUMENT_NAME_TAGS: &[&str] = &["embed", "form", "iframe", "img", "object"];

fn numeric(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit())
}

/// Bearer names of one element under each registry, per HTML §7.3.3.1 (Window)
/// and HTML §3.1.2 (Document). Values from `id` precede values from `name`
/// when the same element contributes both.
fn bearer_names(is_html: bool, tag: &str, id: &str, name: &str) -> (Vec<String>, Vec<String>) {
    let mut win = Vec::new();
    let mut doc = Vec::new();
    if !id.is_empty() && !numeric(id) {
        win.push(id.to_string());
    }
    // HTML §3.1.2 Document named properties:
    // `id` precedes `name` when the same element contributes both.
    // - HTML `object` exposes its non-empty `id` even without `name`.
    // - HTML `img` exposes its non-empty `id` ONLY when it also has a non-empty `name`.
    if is_html && !id.is_empty() && !numeric(id) {
        let doc_id_eligible = tag == "object" || (tag == "img" && !name.is_empty());
        if doc_id_eligible {
            doc.push(id.to_string());
        }
    }
    if is_html && !name.is_empty() && !numeric(name) {
        if WINDOW_NAME_TAGS.contains(&tag) && !win.iter().any(|existing| existing == name) {
            win.push(name.to_string());
        }
        if DOCUMENT_NAME_TAGS.contains(&tag) && !doc.iter().any(|existing| existing == name) {
            doc.push(name.to_string());
        }
    }
    (win, doc)
}

fn element_id_name(node: &diting_dom::tree::Node) -> Option<(bool, String, String, String)> {
    if let NodeData::Element { name, attrs, .. } = &node.data {
        let mut id: Option<&str> = None;
        let mut nm: Option<&str> = None;
        for a in attrs.iter() {
            if a.name.ns == diting_html5ever::ns!() {
                match a.name.local.as_str() {
                    "id" => id = Some(a.value.as_str()),
                    "name" => nm = Some(a.value.as_str()),
                    _ => {}
                }
            }
        }
        let id_s = id.unwrap_or("");
        let nm_s = nm.unwrap_or("");
        if id_s.is_empty() && nm_s.is_empty() {
            return None;
        }
        let is_html = name.ns == diting_html5ever::ns!(html);
        Some((
            is_html,
            name.local.as_str().to_string(),
            id_s.to_string(),
            nm_s.to_string(),
        ))
    } else {
        None
    }
}

/// Document-order connectivity: the plain parent chain (no shadow host
/// jumping) reaches THE document node. Shadow-tree elements fail this even
/// when their host is connected — exactly the registry membership rule.
/// The test names the document node itself rather than the NodeData
/// variant: even with fragments carrying their own variant, membership is
/// about reachability of THE document — a DOMParser document's elements
/// are connected in spec terms yet must not join the main registry.
fn document_order_connected(dom: &DomTree, nid: NodeId) -> bool {
    let document = dom.document();
    let mut cur = Some(nid);
    let mut steps = 0;
    while let Some(id) = cur {
        if steps > 100_000 {
            return false;
        }
        steps += 1;
        if id == document {
            return true;
        }
        let Some(parent) = dom.with_node(id, |n| n.parent) else {
            return false;
        };
        cur = parent;
    }
    false
}

impl NamedRegistry {
    /// Lazy prime: the parser-built tree never passes through mutation ops,
    /// so the first lookup or mutation walks the document once. After this
    /// every change flows through the incremental hooks.
    pub(crate) fn ensure_primed(&mut self, dom: &DomTree) {
        if self.primed {
            return;
        }
        self.primed = true;
        let root = dom.document();
        // `descendants_iter(root)` traverses plain `first_child`/`next_sibling`
        // links only (never crossing shadow hosts), so every yielded node is
        // already guaranteed document-order-connected without per-node ancestor walks.
        for nid in dom.descendants_iter(root) {
            self.register_node(dom, nid);
        }
    }

    /// Register one element if it bears names (idempotent per nid — callers
    /// unregister before re-registering on moves/attr writes).
    fn register_node(&mut self, dom: &DomTree, nid: NodeId) -> NamedDelta {
        let mut delta = NamedDelta::default();
        let Some((is_html, tag, id, nm)) = dom.with_node(nid, element_id_name).flatten() else {
            return delta;
        };
        let (win, doc) = bearer_names(is_html, &tag, &id, &nm);
        if win.is_empty() && doc.is_empty() {
            return delta;
        }
        for n in &win {
            let v = self.window.entry(n.clone()).or_default();
            if !v.contains(&nid) {
                v.push(nid);
                delta.touch(n);
            }
        }
        for n in &doc {
            let v = self.document.entry(n.clone()).or_default();
            if !v.contains(&nid) {
                v.push(nid);
                delta.touch(n);
            }
        }
        self.by_nid.insert(nid, (win, doc));
        delta
    }

    /// Remove one nid from every name it bears. Drained names ride the delta
    /// so the JS getter layer shrinks exactly when the last bearer leaves.
    fn unregister_node(&mut self, nid: NodeId) -> NamedDelta {
        let mut delta = NamedDelta::default();
        let Some((win, doc)) = self.by_nid.remove(&nid) else {
            return delta;
        };
        for n in win {
            if let Some(v) = self.window.get_mut(&n) {
                let before = v.len();
                v.retain(|x| *x != nid);
                if v.len() != before {
                    delta.touch(&n);
                }
                if v.is_empty() {
                    self.window.remove(&n);
                }
            }
        }
        for n in doc {
            if let Some(v) = self.document.get_mut(&n) {
                let before = v.len();
                v.retain(|x| *x != nid);
                if v.len() != before {
                    delta.touch(&n);
                }
                if v.is_empty() {
                    self.document.remove(&n);
                }
            }
        }
        delta
    }

    /// Unregister-then-register a whole subtree — the move/reparent/attr
    /// primitive. Membership is re-evaluated against post-mutation
    /// connectivity when `register` is requested separately; this helper is
    /// the unconditional strip half.
    pub(crate) fn unregister_subtree(&mut self, dom: &DomTree, root: NodeId) -> NamedDelta {
        if self.by_nid.is_empty() {
            return NamedDelta::default();
        }
        let mut delta = NamedDelta::default();
        let mut walk = vec![root];
        walk.extend(dom.descendants(root));
        for nid in walk {
            delta.merge(self.unregister_node(nid));
        }
        delta
    }

    /// Register every connected bearer in a subtree (post-mutation state).
    pub(crate) fn register_subtree(&mut self, dom: &DomTree, root: NodeId) -> NamedDelta {
        let mut delta = NamedDelta::default();
        if !document_order_connected(dom, root) {
            return delta;
        }
        let mut walk = vec![root];
        walk.extend(dom.descendants(root));
        for nid in walk {
            delta.merge(self.register_node(dom, nid));
        }
        delta
    }

    /// Re-evaluate one element after an id/name attribute write. Only
    /// connected elements hold membership, so an attr write on a detached
    /// element is a no-op either way.
    pub(crate) fn refresh_attr(&mut self, dom: &DomTree, nid: NodeId) -> NamedDelta {
        let mut delta = self.unregister_node(nid);
        if document_order_connected(dom, nid) {
            delta.merge(self.register_node(dom, nid));
        }
        delta
    }

    /// Resolution: the tree-ordered bearer nids for a name in the chosen
    /// registry. Empty vec = unknown name. `via` reports per-nid whether the
    /// match came through id or name (iframe-by-name unboxes to the
    /// WindowProxy JS-side; id matches stay elements).
    pub(crate) fn lookup(
        &self,
        dom: &DomTree,
        name: &str,
        document: bool,
    ) -> Vec<(NodeId, &'static str)> {
        let map = if document {
            &self.document
        } else {
            &self.window
        };
        let Some(nids) = map.get(name) else {
            return Vec::new();
        };
        let mut out: Vec<(NodeId, &'static str)> = nids
            .iter()
            .filter_map(|nid| {
                let (is_html, tag, id, nm) = dom.with_node(*nid, element_id_name).flatten()?;
                let via = if is_html && nm == name && DOCUMENT_NAME_TAGS.contains(&tag.as_str()) {
                    "name"
                } else if id == name {
                    "id"
                } else if nm == name {
                    "name"
                } else {
                    "id"
                };
                Some((*nid, via))
            })
            .collect();
        // Tree order, not registration order: sort by document position only
        // when multiple elements share the same name.
        if out.len() > 1 {
            out.sort_by(|a, b| dom.compare_node_order(a.0, b.0).cmp(&0));
        }
        out
    }

    fn ordered_names(&self, dom: &DomTree, document: bool) -> Vec<String> {
        if (document && self.document.is_empty()) || (!document && self.window.is_empty()) {
            return Vec::new();
        }
        let matching_count = if document {
            self.by_nid
                .values()
                .filter(|(_, doc)| !doc.is_empty())
                .count()
        } else {
            self.by_nid
                .values()
                .filter(|(win, _)| !win.is_empty())
                .count()
        };
        if matching_count == 0 {
            return Vec::new();
        }
        let mut seen = HashSet::with_capacity(matching_count);
        let mut out = Vec::with_capacity(matching_count);
        if matching_count <= 8 {
            let mut nids: Vec<NodeId> = self
                .by_nid
                .iter()
                .filter_map(|(&nid, (win, doc))| {
                    let list = if document { doc } else { win };
                    (!list.is_empty()).then_some(nid)
                })
                .collect();
            if nids.len() > 1 {
                nids.sort_by(|a, b| dom.compare_node_order(*a, *b).cmp(&0));
            }
            for nid in nids {
                if let Some((win, doc)) = self.by_nid.get(&nid) {
                    let list = if document { doc } else { win };
                    for name in list {
                        if seen.insert(name.as_str()) {
                            out.push(name.clone());
                        }
                    }
                }
            }
        } else {
            // Single O(N) preorder traversal avoids O(N^2 log N) sibling-chain
            // scans inside `compare_node_order` on pages with hundreds/thousands
            // of ID-bearing elements.
            let mut remaining = matching_count;
            for nid in dom.descendants_iter(dom.document()) {
                if let Some((win, doc)) = self.by_nid.get(&nid) {
                    let list = if document { doc } else { win };
                    if !list.is_empty() {
                        for name in list {
                            if seen.insert(name.as_str()) {
                                out.push(name.clone());
                            }
                        }
                        remaining -= 1;
                        if remaining == 0 {
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    /// Every currently-registered window name in tree order (id before name) —
    /// the boot-time getter install list (parser-built trees never produce deltas).
    pub(crate) fn all_window_names(&self, dom: &DomTree) -> Vec<String> {
        self.ordered_names(dom, false)
    }

    /// Boot-time document-prop stamping list in tree order (id before name,
    /// per HTML §3.1.2 Document supported property names).
    pub(crate) fn all_document_names(&self, dom: &DomTree) -> Vec<String> {
        self.ordered_names(dom, true)
    }
}
