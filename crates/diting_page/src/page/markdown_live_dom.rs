//! Zero-serialization live-DOM adapter (`LiveDom`) over `DomReadView` for
//! Markdown export — supporting Shadow DOM + `<slot>` projection, embedded
//! `<iframe>` subdocuments with per-frame base URLs, and live form controls
//! (aligned with Moli's `markdown_dump/live_dom.rs`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use diting_dom::{DomReadView, EmbeddedDoc, NodeData, NodeId};
use diting_html2md::{parse_srcset, resource_url_attributes, Dom, NodeKind};
use url::Url;

#[derive(Default)]
struct ProjectionCache {
    parents: HashMap<NodeId, Option<NodeId>>,
    slot_children: HashMap<NodeId, Option<Rc<[NodeId]>>>,
}

pub(super) struct LiveDom<'a> {
    view: &'a DomReadView<'a>,
    frame_map: &'a HashMap<NodeId, EmbeddedDoc>,
    frame_reverse: HashMap<NodeId, NodeId>,
    has_shadow_roots: bool,
    has_computed_styles: bool,
    projection: RefCell<ProjectionCache>,
    resolved_urls: HashMap<(NodeId, &'static str), String>,
}

impl<'a> LiveDom<'a> {
    pub(super) fn new(
        view: &'a DomReadView<'a>,
        frame_map: &'a HashMap<NodeId, EmbeddedDoc>,
        root_base: Option<&Url>,
        roots: &[NodeId],
    ) -> Self {
        let frame_reverse: HashMap<NodeId, NodeId> = frame_map
            .iter()
            .map(|(&iframe_id, embedded)| (embedded.doc_node, iframe_id))
            .collect();
        let mut live = Self {
            view,
            frame_map,
            frame_reverse,
            has_shadow_roots: view.has_shadow_roots(),
            has_computed_styles: false,
            projection: RefCell::new(ProjectionCache::default()),
            resolved_urls: HashMap::new(),
        };
        let mut resolved_urls = HashMap::new();
        let mut visited_docs = HashSet::new();
        let mut visited_nodes = HashSet::new();
        let limit = view.node_slot_count().saturating_mul(2).max(64);
        for &root in roots {
            live.collect_resolved_urls(
                root,
                root_base,
                &mut visited_docs,
                &mut visited_nodes,
                &mut resolved_urls,
                limit,
            );
        }
        live.resolved_urls = resolved_urls;
        live
    }

    pub(super) fn with_computed_styles(mut self, has_computed_styles: bool) -> Self {
        self.has_computed_styles = has_computed_styles;
        self
    }

    fn assigned_children(&self, slot: NodeId) -> Option<Rc<[NodeId]>> {
        if let Some(cached) = self.projection.borrow().slot_children.get(&slot) {
            return cached.clone();
        }
        let assigned = self.view.assigned_nodes(slot).unwrap_or_default();
        let result: Option<Rc<[NodeId]>> = (!assigned.is_empty()).then(|| assigned.into());
        let mut cache = self.projection.borrow_mut();
        if let Some(children) = &result {
            for &child in children.iter() {
                cache.parents.insert(child, Some(slot));
            }
        }
        cache.slot_children.insert(slot, result.clone());
        result
    }

    fn populate_shadow_slots(&self, shadow_root: NodeId) {
        let limit = self.view.node_slot_count() + 1;
        let mut stack = vec![shadow_root];
        let mut steps = 0usize;
        while let Some(cur) = stack.pop() {
            steps += 1;
            if steps > limit {
                break;
            }
            let Some(n) = self.view.get(cur) else {
                continue;
            };
            if n.as_element().is_some_and(|el| {
                el.ns.as_str() == "http://www.w3.org/1999/xhtml" && el.local.as_str() == "slot"
            }) {
                let _ = self.assigned_children(cur);
            }
            let mut c = n.first_child;
            while let Some(cid) = c {
                stack.push(cid);
                c = self.view.get(cid).and_then(|cn| cn.next_sibling);
            }
        }
    }

    fn parent_node(&self, node: NodeId) -> Option<NodeId> {
        if let Some(&iframe_id) = self.frame_reverse.get(&node) {
            return Some(iframe_id);
        }
        let native_parent = self.view.get(node)?.parent?;
        if !self.has_shadow_roots {
            return Some(native_parent);
        }
        let parent = self.view.get(native_parent)?;
        let Some(el) = parent.as_element() else {
            if matches!(parent.data, NodeData::DocumentFragment) {
                return self.view.shadow_host(native_parent).or(Some(native_parent));
            }
            return Some(native_parent);
        };
        if el.ns.as_str() == "http://www.w3.org/1999/xhtml" && el.local.as_str() == "slot" {
            return self
                .assigned_children(native_parent)
                .is_none()
                .then_some(native_parent);
        }
        let Some(shadow_root) = self.view.shadow_root(native_parent) else {
            return Some(native_parent);
        };
        if let Some(&cached) = self.projection.borrow().parents.get(&node) {
            return cached;
        }
        self.populate_shadow_slots(shadow_root);
        let resolved = self
            .projection
            .borrow()
            .parents
            .get(&node)
            .copied()
            .flatten();
        self.projection.borrow_mut().parents.insert(node, resolved);
        resolved
    }

    fn is_hidden_in_cell(&self, node: NodeId) -> bool {
        if self.has_computed_styles {
            return false;
        }
        let Some(n) = self.view.get(node) else {
            return false;
        };
        let inline_display = n.get_attribute("style").and_then(inline_display_is_none);
        let hidden_attr = n
            .get_attribute("hidden")
            .is_some_and(|v| !v.trim().eq_ignore_ascii_case("until-found"));
        let has_hidden_marker = match inline_display {
            Some(true) => true,
            Some(false) => false,
            None => hidden_attr,
        };
        if !has_hidden_marker {
            return false;
        }
        let mut cur = self.parent_node(node);
        for _ in 0..=self.view.node_slot_count() {
            let Some(pid) = cur else {
                break;
            };
            let Some(pn) = self.view.get(pid) else {
                break;
            };
            if let Some(el) = pn.as_element() {
                let tag = el.local.as_str();
                if tag.eq_ignore_ascii_case("td")
                    || tag.eq_ignore_ascii_case("th")
                    || pn.get_attribute("role").is_some_and(|r| {
                        r.split_ascii_whitespace().any(|tok| {
                            tok.eq_ignore_ascii_case("cell")
                                || tok.eq_ignore_ascii_case("columnheader")
                                || tok.eq_ignore_ascii_case("gridcell")
                        })
                    })
                {
                    return true;
                }
                if tag.eq_ignore_ascii_case("table") {
                    break;
                }
            }
            cur = self.parent_node(pid);
        }
        false
    }

    fn collect_resolved_urls(
        &self,
        root: NodeId,
        base: Option<&Url>,
        visited_docs: &mut HashSet<NodeId>,
        visited_nodes: &mut HashSet<NodeId>,
        out: &mut HashMap<(NodeId, &'static str), String>,
        limit: usize,
    ) {
        enum Step {
            Visit(NodeId),
            PopBase,
        }

        let mut base_stack: Vec<Option<Url>> = vec![base.cloned()];
        let mut stack = vec![Step::Visit(root)];
        let mut steps = 0usize;

        while let Some(step) = stack.pop() {
            match step {
                Step::PopBase => {
                    base_stack.pop();
                }
                Step::Visit(id) => {
                    steps += 1;
                    if steps > limit || !visited_nodes.insert(id) {
                        continue;
                    }
                    let Some(node) = self.view.get(id) else {
                        continue;
                    };
                    let cur_base = base_stack.last().and_then(|b| b.as_ref());

                    if let NodeData::Element { name, .. } = &node.data {
                        let tag = name.local.as_str();
                        for attr_name in resource_url_attributes(tag) {
                            if let Some(raw) = node.get_attribute(attr_name) {
                                let resolved =
                                    if attr_name == "srcset" || attr_name == "data-srcset" {
                                        resolve_srcset_against(raw, cur_base)
                                    } else {
                                        resolve_url_against(raw, cur_base)
                                    };
                                if let Some(abs) = resolved {
                                    out.insert((id, attr_name), abs);
                                }
                            }
                        }

                        if let Some(embedded) = self.frame_map.get(&id) {
                            if visited_docs.insert(embedded.doc_node) {
                                let child_base = Url::parse(&embedded.base_url)
                                    .ok()
                                    .or_else(|| {
                                        cur_base.and_then(|b| b.join(&embedded.base_url).ok())
                                    })
                                    .or_else(|| cur_base.cloned());
                                base_stack.push(child_base);
                                stack.push(Step::PopBase);
                                stack.push(Step::Visit(embedded.doc_node));
                            }
                            continue;
                        }
                    }

                    let kids: Vec<NodeId> = self.children(id).take(limit).collect();
                    for cid in kids.into_iter().rev() {
                        stack.push(Step::Visit(cid));
                    }
                }
            }
        }
    }
}

/// Parses inline `style` `display` declarations with CSS cascade + `!important`
/// precedence, returning `Some(true)` for `display: none`, `Some(false)` for an
/// explicit non-`none` `display`, and `None` when `display` is not declared.
fn inline_display_is_none(style: &str) -> Option<bool> {
    let mut display: Option<(bool, bool)> = None;
    for decl in style.split(';') {
        let Some((prop, val)) = decl.split_once(':') else {
            continue;
        };
        if !prop.trim().eq_ignore_ascii_case("display") {
            continue;
        }
        let lower = val.trim().to_ascii_lowercase();
        let important = lower.trim_end().ends_with("!important");
        let clean = lower.trim_end_matches("!important").trim();
        if clean.is_empty() {
            continue;
        }
        if !display.is_some_and(|(_, prev_imp)| prev_imp && !important) {
            display = Some((clean == "none", important));
        }
    }
    display.map(|(is_none, _)| is_none)
}

fn static_url_attr_key(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("href") {
        Some("href")
    } else if name.eq_ignore_ascii_case("src") {
        Some("src")
    } else if name.eq_ignore_ascii_case("srcset") {
        Some("srcset")
    } else if name.eq_ignore_ascii_case("data-srcset") {
        Some("data-srcset")
    } else if name.eq_ignore_ascii_case("poster") {
        Some("poster")
    } else if name.eq_ignore_ascii_case("data-src") {
        Some("data-src")
    } else if name.eq_ignore_ascii_case("data-lazy-src") {
        Some("data-lazy-src")
    } else if name.eq_ignore_ascii_case("data-original") {
        Some("data-original")
    } else {
        None
    }
}

fn resolve_url_against(raw: &str, base: Option<&Url>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed == "about:blank"
        || trimmed.to_ascii_lowercase().starts_with("javascript:")
        || trimmed.to_ascii_lowercase().starts_with("vbscript:")
        || trimmed.to_ascii_lowercase().starts_with("data:")
    {
        return None;
    }
    let base = base?;
    base.join(trimmed).ok().map(String::from)
}

fn resolve_srcset_against(raw: &str, base: Option<&Url>) -> Option<String> {
    let base = base?;
    let candidates = parse_srcset(raw);
    if candidates.is_empty() {
        return None;
    }
    let mut parts = Vec::with_capacity(candidates.len());
    let mut any_changed = false;
    for cand in candidates {
        let resolved = resolve_url_against(cand.url, Some(base));
        let url_str = match resolved {
            Some(ref abs) => {
                if abs != cand.url {
                    any_changed = true;
                }
                abs.as_str()
            }
            None => cand.url,
        };
        if cand.descriptor.is_empty() {
            parts.push(url_str.to_string());
        } else {
            parts.push(format!("{url_str} {}", cand.descriptor));
        }
    }
    any_changed.then(|| parts.join(", "))
}

struct NativeChildIter<'a> {
    view: &'a DomReadView<'a>,
    next: Option<NodeId>,
    remaining: usize,
}

impl<'a> NativeChildIter<'a> {
    fn new(view: &'a DomReadView<'a>, parent: NodeId) -> Self {
        Self {
            view,
            next: view.get(parent).and_then(|n| n.first_child),
            remaining: view.node_slot_count() + 1,
        }
    }
}

impl Iterator for NativeChildIter<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        let cur = self.next?;
        if self.remaining == 0 {
            self.next = None;
            return None;
        }
        self.remaining -= 1;
        self.next = self.view.get(cur).and_then(|n| n.next_sibling);
        Some(cur)
    }
}

struct ProjectedChildIter {
    nodes: Rc<[NodeId]>,
    next: usize,
}

impl Iterator for ProjectedChildIter {
    type Item = NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        let id = self.nodes.get(self.next).copied()?;
        self.next += 1;
        Some(id)
    }
}

enum LiveChildren<'a> {
    Native(NativeChildIter<'a>),
    Projected(ProjectedChildIter),
    Single(std::option::IntoIter<NodeId>),
}

impl Iterator for LiveChildren<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Native(it) => it.next(),
            Self::Projected(it) => it.next(),
            Self::Single(it) => it.next(),
        }
    }
}

impl Dom for LiveDom<'_> {
    type NodeId = NodeId;

    fn node_kind(&self, node: Self::NodeId) -> NodeKind<'_> {
        let Some(n) = self.view.get(node) else {
            return NodeKind::Other;
        };
        match &n.data {
            NodeData::Document | NodeData::DocumentFragment => NodeKind::Document,
            NodeData::Element { name, .. } => {
                if self.frame_map.contains_key(&node) {
                    NodeKind::Document
                } else if self.is_hidden_in_cell(node) {
                    NodeKind::Other
                } else {
                    NodeKind::Element(name.local.as_str())
                }
            }
            NodeData::Text { contents } => NodeKind::Text(contents.as_str()),
            NodeData::Doctype { .. }
            | NodeData::Comment { .. }
            | NodeData::ProcessingInstruction { .. } => NodeKind::Other,
        }
    }

    fn first_child(&self, node: Self::NodeId) -> Option<Self::NodeId> {
        self.children(node).next()
    }

    fn next_sibling(&self, node: Self::NodeId) -> Option<Self::NodeId> {
        if self.frame_reverse.contains_key(&node) {
            return None;
        }
        let n = self.view.get(node)?;
        if !self.has_shadow_roots {
            return n.next_sibling;
        }
        let native_parent = n.parent?;
        let boundary_parent = self.view.shadow_root(native_parent).is_some()
            || self.view.get(native_parent).is_some_and(|pn| {
                matches!(pn.data, NodeData::DocumentFragment)
                    || pn.as_element().is_some_and(|el| {
                        el.ns.as_str() == "http://www.w3.org/1999/xhtml"
                            && el.local.as_str() == "slot"
                    })
            });
        if boundary_parent {
            let parent = self.parent_node(node)?;
            let mut kids = self.children(parent);
            kids.find(|&c| c == node)?;
            return kids.next();
        }
        n.next_sibling
    }

    fn children(&self, node: Self::NodeId) -> impl Iterator<Item = Self::NodeId> {
        if let Some(embedded) = self.frame_map.get(&node) {
            return LiveChildren::Single(Some(embedded.doc_node).into_iter());
        }
        if self.has_shadow_roots {
            if let Some(shadow_root) = self.view.shadow_root(node) {
                return LiveChildren::Native(NativeChildIter::new(self.view, shadow_root));
            }
            if let Some(n) = self.view.get(node) {
                if let Some(el) = n.as_element() {
                    if el.ns.as_str() == "http://www.w3.org/1999/xhtml"
                        && el.local.as_str() == "slot"
                    {
                        if let Some(assigned) = self.assigned_children(node) {
                            return LiveChildren::Projected(ProjectedChildIter {
                                nodes: assigned,
                                next: 0,
                            });
                        }
                    }
                }
            }
        }
        LiveChildren::Native(NativeChildIter::new(self.view, node))
    }

    fn attribute(&self, node: Self::NodeId, name: &str) -> Option<&str> {
        let n = self.view.get(node)?;
        if let Some(el) = n.as_element() {
            let local = el.local.as_str();
            if (name.eq_ignore_ascii_case("checked") && local.eq_ignore_ascii_case("input"))
                || (name.eq_ignore_ascii_case("selected") && local.eq_ignore_ascii_case("option"))
            {
                if let Some(checked) = n.live_checked() {
                    return checked.then_some("");
                }
            }
        }
        if let Some(key) = static_url_attr_key(name) {
            if let Some(resolved) = self.resolved_urls.get(&(node, key)) {
                return Some(resolved.as_str());
            }
        }
        n.get_attribute(name)
    }

    fn control_value(&self, node: Self::NodeId) -> Option<&str> {
        self.view.get(node)?.live_value()
    }
}
