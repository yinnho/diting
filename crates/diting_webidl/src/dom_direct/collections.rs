//! `HTMLAllCollection` (`document.all`) descendant queries over [`DirectDom`].

use diting_dom::diting_html5ever;
use diting_dom::tree::Node;

use super::DirectDom;

impl<'a> DirectDom<'a> {
    fn walk_descendant_elements(self, root_nid: i32, mut visit: impl FnMut(i32, &Node) -> bool) {
        let root = self.query_root(root_nid);
        let view = self.0.read_view();
        let cap = view.node_slot_count();
        let mut stack = Vec::new();
        let Some(root_node) = view.get(root) else {
            return;
        };
        // When `root_nid` points to an Element itself (e.g. a child iframe or
        // DOMParser document's `_root` `<html>` element), visit `root` and its
        // descendants without walking `root`'s siblings.
        if root_node.is_element() && !visit(root.raw() as i32, root_node) {
            return;
        }
        if let Some(fc) = root_node.first_child {
            stack.push(fc);
        }
        let mut steps = 0usize;
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(node) = view.get(id) else {
                continue;
            };
            if let Some(ns) = node.next_sibling {
                stack.push(ns);
            }
            if let Some(fc) = node.first_child {
                stack.push(fc);
            }
            if node.is_element() && !visit(id.raw() as i32, node) {
                break;
            }
        }
    }

    /// All descendant `Element` node IDs in tree order under `root_nid`
    /// (`root_nid < 0` walks the main document).
    pub(crate) fn all_element_nids(self, root_nid: i32) -> Vec<i32> {
        let mut out = Vec::new();
        self.walk_descendant_elements(root_nid, |nid, _| {
            out.push(nid);
            true
        });
        out
    }

    /// Count of descendant `Element` nodes under `root_nid` without allocating.
    pub(crate) fn all_element_count(self, root_nid: i32) -> u32 {
        let mut count = 0u32;
        self.walk_descendant_elements(root_nid, |_, _| {
            count = count.saturating_add(1);
            true
        });
        count
    }

    /// Returns the `idx`-th descendant `Element` node ID in tree order.
    pub(crate) fn all_element_at(self, root_nid: i32, idx: u32) -> Option<i32> {
        let mut cur = 0u32;
        let mut hit = None;
        self.walk_descendant_elements(root_nid, |nid, _| {
            if cur == idx {
                hit = Some(nid);
                return false;
            }
            cur += 1;
            true
        });
        hit
    }

    /// HTML Living Standard §2.6.2.1 `HTMLAllCollection` named lookup:
    /// elements in tree order whose `id` equals `want`, OR HTML-namespace
    /// `"all"-named` elements whose `name` attribute equals `want`.
    pub(crate) fn all_named_nids(self, root_nid: i32, want: &str) -> Vec<i32> {
        if want.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        self.walk_descendant_elements(root_nid, |nid, node| {
            if node.get_attribute("id") == Some(want)
                || (is_html_all_named_node(node) && node.get_attribute("name") == Some(want))
            {
                out.push(nid);
            }
            true
        });
        out
    }

    /// Deduplicated tree-order list of supported property names for
    /// `HTMLAllCollection` (`document.all`).
    pub(crate) fn all_supported_names(self, root_nid: i32) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        self.walk_descendant_elements(root_nid, |_, node| {
            if let Some(id) = node.get_attribute("id").filter(|s| !s.is_empty()) {
                if seen.insert(id.to_string()) {
                    out.push(id.to_string());
                }
            }
            if is_html_all_named_node(node) {
                if let Some(nm) = node.get_attribute("name").filter(|s| !s.is_empty()) {
                    if seen.insert(nm.to_string()) {
                        out.push(nm.to_string());
                    }
                }
            }
            true
        });
        out
    }
}

#[inline]
pub(crate) fn is_html_all_named_tag(local: &str) -> bool {
    matches!(
        local,
        "a" | "button"
            | "embed"
            | "form"
            | "frame"
            | "frameset"
            | "iframe"
            | "img"
            | "input"
            | "map"
            | "meta"
            | "object"
            | "select"
            | "textarea"
    )
}

#[inline]
fn is_html_all_named_node(node: &Node) -> bool {
    node.as_element().is_some_and(|qn| {
        qn.ns == diting_html5ever::ns!(html) && is_html_all_named_tag(qn.local.as_str())
    })
}
