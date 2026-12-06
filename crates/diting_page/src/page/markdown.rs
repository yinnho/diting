//! Zero-serialization live-DOM -> Markdown conversion on `Page` via
//! `diting_html2md`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use diting_dom::{DomReadView, EmbeddedDoc, NodeData, NodeId};
use diting_html2md::{parse_srcset, resource_url_attributes, Converter, Dom, NodeKind, Options};
use url::Url;

use super::Page;

impl Page {
    /// Convert the live rendered DOM directly to Markdown, supporting Shadow
    /// DOM + `<slot>` projection, loaded `<iframe>` subdocuments with their own
    /// base URLs, live form control values, and optional CSS selector scoping.
    pub fn export_rendered_markdown(&mut self, selector: Option<&str>) -> String {
        if selector.map(str::trim).is_none_or(str::is_empty)
            && self.content_type().eq_ignore_ascii_case("text/plain")
        {
            if let Some(plain) = self
                .with_dom(|dom| {
                    let body = dom.query_selector("body").ok().flatten()?;
                    let children = dom.children(body);
                    if children.len() == 1
                        && dom
                            .with_node(children[0], |n| {
                                n.as_element()
                                    .is_some_and(|el| el.local.as_str().eq_ignore_ascii_case("pre"))
                            })
                            .unwrap_or(false)
                    {
                        Some(dom.text_content(children[0]))
                    } else {
                        None
                    }
                })
                .flatten()
            {
                return plain;
            }
        }
        let (base_url_str, frame_map) = self.collect_frame_map_and_base(true);
        let styles = self.js.as_ref().and_then(|js| js.export_markdown_styles());
        self.with_dom(|dom| {
            let sel_roots = selector
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|sel| dom.query_selector_all(sel).ok())
                .filter(|roots| !roots.is_empty());

            let doc_el = dom.query_selector("html").ok().flatten();
            let body_el = dom.query_selector("body").ok().flatten();
            let view = dom.read_view();
            let base_url = Url::parse(&base_url_str).ok();
            let roots = sel_roots.unwrap_or_else(|| vec![view.document()]);
            let live = LiveDom::new(&view, &frame_map, base_url.as_ref(), &roots);

            let md_opts = Options {
                emit_anchors: false,
                ..Options::default()
            };
            let mut parts = Vec::new();
            if let Some(style_map) = styles.as_ref() {
                let md_dom = super::markdown_visibility::MarkdownDom::new(
                    &live, style_map, &roots, doc_el, body_el,
                );
                for root in roots {
                    let md = Converter::new(md_opts.clone()).convert(&md_dom, root);
                    if !md.is_empty() {
                        parts.push(md);
                    }
                }
            } else {
                for root in roots {
                    let md = Converter::new(md_opts.clone()).convert(&live, root);
                    if !md.is_empty() {
                        parts.push(md);
                    }
                }
            }
            parts.join("\n\n")
        })
        .unwrap_or_default()
    }
}

#[derive(Default)]
struct ProjectionCache {
    parents: HashMap<NodeId, Option<NodeId>>,
    slot_children: HashMap<NodeId, Option<Rc<[NodeId]>>>,
}

struct LiveDom<'a> {
    view: &'a DomReadView<'a>,
    frame_map: &'a HashMap<NodeId, EmbeddedDoc>,
    frame_reverse: HashMap<NodeId, NodeId>,
    has_shadow_roots: bool,
    projection: RefCell<ProjectionCache>,
    resolved_urls: HashMap<(NodeId, &'static str), String>,
}

impl<'a> LiveDom<'a> {
    fn new(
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
        let Some(n) = self.view.get(node) else {
            return false;
        };
        let has_hidden_marker = n
            .get_attribute("hidden")
            .is_some_and(|v| !v.trim().eq_ignore_ascii_case("until-found"))
            || n.get_attribute("style")
                .is_some_and(has_display_none_inline);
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
                    || pn
                        .get_attribute("role")
                        .is_some_and(|r| matches!(r.trim(), "cell" | "columnheader" | "gridcell"))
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
}

fn has_display_none_inline(style: &str) -> bool {
    let lower = style.to_ascii_lowercase();
    lower.split(';').any(|d| {
        d.split_once(':').is_some_and(|(k, v)| {
            k.trim() == "display" && v.trim().trim_end_matches("!important").trim() == "none"
        })
    })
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

impl LiveDom<'_> {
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
        if self.view.shadow_root(native_parent).is_some() {
            let parent = self.parent_node(node)?;
            let mut kids = self.children(parent);
            kids.find(|&c| c == node)?;
            return kids.next();
        }
        if self
            .view
            .get(native_parent)
            .and_then(|pn| pn.as_element())
            .is_some_and(|el| {
                el.ns.as_str() == "http://www.w3.org/1999/xhtml" && el.local.as_str() == "slot"
            })
            && self.assigned_children(native_parent).is_some()
        {
            return None;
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
        if name.eq_ignore_ascii_case("checked")
            && n.as_element()
                .is_some_and(|el| el.local.as_str().eq_ignore_ascii_case("input"))
        {
            if let Some(checked) = n.live_checked() {
                return checked.then_some("");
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use diting_dom::{parse_html, EmbeddedDoc, NodeData, ShadowRootMode};

    use super::*;
    use crate::context::BrowserContext;

    #[test]
    fn live_dom_projects_shadow_slots_frames_and_live_controls() {
        let dom = parse_html(
            r#"<html><body>
                <my-card><p slot="title"><a href="/guide">Guide</a></p></my-card>
                <div id="slot-src"><slot name="title">Fallback Title</slot></div>
                <iframe src="https://sub.invalid/app/"></iframe>
                <input type="text" value="stale">
                <input type="checkbox">
            </body></html>"#,
        );
        let doc = dom.document();
        let host = dom.query_selector("my-card").unwrap().unwrap();
        let shadow = dom.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let slot_src = dom.query_selector("#slot-src").unwrap().unwrap();
        let slot_el = dom.query_selector("slot").unwrap().unwrap();
        dom.append_child(shadow, slot_el);
        dom.remove(slot_src);

        let iframe = dom.query_selector("iframe").unwrap().unwrap();
        let child_dom = parse_html(r#"<img src="pic.png" alt="SubPic">"#);
        let child_img = child_dom.query_selector("img").unwrap().unwrap();
        let child_doc_in_main = dom.new_node(NodeData::Document);
        if let Some(img_node) = child_dom.get_node(child_img) {
            let cloned_img = dom.new_node(img_node.data.clone());
            dom.append_child(child_doc_in_main, cloned_img);
        }
        let mut frame_map = HashMap::new();
        frame_map.insert(
            iframe,
            EmbeddedDoc {
                doc_node: child_doc_in_main,
                base_url: "https://sub.invalid/app/".to_string(),
            },
        );

        let text_input = dom.query_selector("input[type=text]").unwrap().unwrap();
        dom.with_node_mut(text_input, |n| n.set_live_value("fresh value".to_string()));
        let checkbox = dom.query_selector("input[type=checkbox]").unwrap().unwrap();
        dom.with_node_mut(checkbox, |n| n.set_live_checked(true));

        let view = dom.read_view();
        let base = Url::parse("https://root.invalid/index.html").unwrap();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, Some(&base), &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);

        assert!(md.contains("[Guide](https://root.invalid/guide)"), "{md}");
        assert!(!md.contains("Fallback Title"), "{md}");
        assert!(
            md.contains("![SubPic](https://sub.invalid/app/pic.png)"),
            "{md}"
        );
        assert!(md.contains("fresh value"), "{md}");
        assert!(!md.contains("stale"), "{md}");
        assert!(md.contains("☑"), "{md}");
    }

    #[test]
    fn page_export_rendered_markdown_scopes_by_selector() {
        let ctx = Arc::new(BrowserContext::with_storage_and_network(
            "md-test".into(),
            None,
            false,
            None,
            None,
            true,
            None,
        ));
        let mut page = Page::new("md-test-page".into(), ctx);
        page.dom = Some(parse_html(
            r#"<html><body><nav>Nav Chrome</nav><main id="content"><h1>Article Title</h1></main></body></html>"#,
        ));
        page.url = Some(Url::parse("https://root.invalid/post").unwrap());

        let md = page.export_rendered_markdown(Some("#content"));
        assert!(md.contains("# Article Title"), "got: {md}");
        assert!(!md.contains("Nav Chrome"), "got: {md}");
    }

    #[test]
    fn markdown_dom_applies_computed_visibility_disclosures_and_layout_boundaries() {
        use super::super::markdown_visibility::MarkdownDom;
        use diting_js::MarkdownStyle;

        let dom = parse_html(
            r#"<html><body>
                <div id="hidden-box">Secret</div>
                <div id="vis-parent">Veiled<span id="vis-child">Shown</span></div>
                <div id="cv-box">Skipped CV</div>
                <button aria-expanded="false" aria-controls="panel1">Tab</button>
                <div id="panel-wrap"><section id="panel1">Tab Content</section></div>
                <div id="flex-col"><span>Row1</span><span>Row2</span></div>
                <p>H<span id="sub">2</span>O and x<span id="sup">2</span></p>
            </body></html>"#,
        );
        let doc = dom.document();
        let doc_el = dom.query_selector("html").unwrap().unwrap();
        let body_el = dom.query_selector("body").unwrap().unwrap();
        let mut styles = HashMap::new();

        let hidden_box = dom.query_selector("#hidden-box").unwrap().unwrap();
        styles.insert(
            hidden_box,
            MarkdownStyle {
                display_none: true,
                ..Default::default()
            },
        );
        let vis_parent = dom.query_selector("#vis-parent").unwrap().unwrap();
        styles.insert(
            vis_parent,
            MarkdownStyle {
                visibility_hidden: true,
                own_visibility: true,
                ..Default::default()
            },
        );
        let vis_child = dom.query_selector("#vis-child").unwrap().unwrap();
        styles.insert(
            vis_child,
            MarkdownStyle {
                own_visibility: true,
                ..Default::default()
            },
        );
        let cv_box = dom.query_selector("#cv-box").unwrap().unwrap();
        styles.insert(
            cv_box,
            MarkdownStyle {
                hides_contents: true,
                ..Default::default()
            },
        );
        let panel_wrap = dom.query_selector("#panel-wrap").unwrap().unwrap();
        styles.insert(
            panel_wrap,
            MarkdownStyle {
                display_none: true,
                ..Default::default()
            },
        );
        let flex_col = dom.query_selector("#flex-col").unwrap().unwrap();
        styles.insert(
            flex_col,
            MarkdownStyle {
                display_flex_col: true,
                ..Default::default()
            },
        );
        for span_id in ["#flex-col span", "#sub", "#sup"] {
            for nid in dom.query_selector_all(span_id).unwrap() {
                let mut st = MarkdownStyle {
                    display_inline: true,
                    ..Default::default()
                };
                if span_id == "#sub" {
                    st.is_sub = true;
                } else if span_id == "#sup" {
                    st.is_sup = true;
                }
                styles.insert(nid, st);
            }
        }

        let view = dom.read_view();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md_dom = MarkdownDom::new(&live, &styles, &roots, Some(doc_el), Some(body_el));
        let md = Converter::new(Options::default()).convert(&md_dom, doc);

        assert!(!md.contains("Secret"), "display:none suppressed: {md}");
        assert!(!md.contains("Veiled"), "visibility:hidden veiled: {md}");
        assert!(md.contains("Shown"), "visibility:visible restored: {md}");
        assert!(
            !md.contains("Skipped CV"),
            "content-visibility:hidden: {md}"
        );
        assert!(md.contains("Tab Content"), "disclosure preserved: {md}");
        assert!(
            md.contains("Row1\n\nRow2") || md.contains("Row1\nRow2"),
            "flex-col item block boundary: {md}"
        );
        assert!(md.contains("<sub>2</sub>"), "sub preserved: {md}");
        assert!(md.contains("<sup>2</sup>"), "sup preserved: {md}");
    }

    #[test]
    fn table_with_hidden_list_in_cell_renders_as_markdown_pipe_table() {
        let html = r#"<!doctype html><html><body>
            <table>
                <thead><tr><th>Rank</th><th>Song</th><th>Artist</th></tr></thead>
                <tbody>
                    <tr>
                        <td>1</td>
                        <td>First Song</td>
                        <td>
                            <a href="https://example.com/a">Artist A</a>
                            <div style="display:none;"><ul><li>Hidden Popup</li></ul></div>
                            <template><ul><li>Template Popup</li></ul></template>
                        </td>
                    </tr>
                </tbody>
            </table>
        </body></html>"#;
        let dom = parse_html(html);
        let view = dom.read_view();
        let doc = view.document();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);
        assert!(
            !md.contains("<table>") && !md.contains("<td>"),
            "hidden <ul> inside <td> must not force raw HTML table fallback: {md}"
        );
        assert!(
            md.contains("| Rank | Song | Artist |"),
            "expected GFM pipe table header: {md}"
        );
        assert!(
            md.contains("| 1 | First Song | [Artist A](https://example.com/a) |"),
            "expected GFM pipe table row: {md}"
        );
    }

    #[test]
    fn presentational_tables_flatten_while_spanned_tables_preserve_html_structure() {
        let html = r#"<!doctype html><html><body>
            <table role="presentation">
                <tbody><tr><td>Layout A</td><td>Layout B</td></tr></tbody>
            </table>
            <table>
                <thead><tr><th colspan="2">Group</th></tr></thead>
                <tbody><tr><td>A</td><td>B</td></tr></tbody>
            </table>
        </body></html>"#;
        let dom = parse_html(html);
        let view = dom.read_view();
        let doc = view.document();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);
        assert!(
            !md.contains("| Layout A | Layout B |") && md.contains("Layout A\n\nLayout B"),
            "presentational table must expand into blocks: {md}"
        );
        assert!(
            md.contains("<table>") && md.contains("colspan=\"2\""),
            "table with colspan > 1 must preserve structure via HTML fallback: {md}"
        );
    }

    #[test]
    fn commonmark_escaping_protects_block_and_inline_triggers() {
        let html = r#"<!doctype html><html><body>
            <p># Real hash heading text</p>
            <p>1. Ordered lookalike</p>
            <p>quote `tick` text</p>
            <table>
                <thead><tr><th>Version</th><th>Cmd</th></tr></thead>
                <tbody><tr><td>v2.22.0</td><td><code>a|b</code></td></tr></tbody>
            </table>
        </body></html>"#;
        let dom = parse_html(html);
        let view = dom.read_view();
        let doc = view.document();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);
        assert!(
            md.contains("\\# Real hash heading text"),
            "must escape ATX heading lookalike: {md}"
        );
        assert!(
            md.contains("1\\. Ordered lookalike"),
            "must escape ordered list lookalike: {md}"
        );
        assert!(
            md.contains("\\`tick\\`"),
            "must backslash-escape literal backticks: {md}"
        );
        assert!(
            md.contains("| v2.22.0 | `a\\|b` |"),
            "table cells must escape pipe inside code spans: {md}"
        );
    }

    #[test]
    fn aria_hidden_subtree_accessible_buttons_and_heading_anchors() {
        let html = r##"<!doctype html><html><body>
            <a href="#basic">Jump to Basic</a>
            <h3 id="basic">Basic</h3>
            <div>
                <button aria-label="Save"><svg aria-hidden="true"></svg></button>
                <button aria-hidden="true" aria-label="Hidden Action"></button>
                <button>Visible Button</button>
            </div>
            <table>
                <thead>
                    <tr>
                        <th>
                            <span>Name</span>
                            <span aria-hidden="true">
                                <span role="img" aria-label="caret-up"><svg aria-hidden="true"></svg></span>
                            </span>
                        </th>
                    </tr>
                </thead>
                <tbody>
                    <tr aria-hidden="true"><td></td></tr>
                    <tr><td>Alice</td></tr>
                </tbody>
            </table>
        </body></html>"##;
        let dom = parse_html(html);
        let view = dom.read_view();
        let doc = view.document();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);
        assert!(
            md.contains("### <span id=\"basic\"></span>Basic"),
            "referenced heading target must stay inside ATX heading: {md}"
        );
        assert!(
            md.contains("Save") && !md.contains("Hidden Action"),
            "accessible icon button keeps aria-label while aria-hidden button omits it: {md}"
        );
        assert!(
            md.contains("Visible Button"),
            "visible button text must be preserved: {md}"
        );
        assert!(
            !md.contains("caret-up"),
            "aria-hidden subtree must not synthesize accessible fallback labels: {md}"
        );
        assert!(
            md.contains("| Name |\n| --- |\n| Alice |"),
            "empty aria-hidden measure row must be omitted: {md}"
        );
    }

    #[test]
    fn css_clip_path_measure_row_and_inline_block_spacing() {
        use super::super::markdown_visibility::MarkdownDom;
        use diting_js::MarkdownStyle;

        let dom = parse_html(
            r#"<!doctype html><html><body>
                <a href="https://login.example/"><i id="ico">NAVER</i>Login</a>
                <table>
                    <thead><tr><th>Col<span id="sr1" aria-hidden="true">↦</span></th></tr></thead>
                    <tbody>
                        <tr aria-hidden="true"><td><div id="meas">Duplicate Header</div></td></tr>
                        <tr><td>Val<span id="sr2">(external)</span></td></tr>
                    </tbody>
                </table>
            </body></html>"#,
        );
        let doc = dom.document();
        let doc_el = dom.query_selector("html").unwrap().unwrap();
        let body_el = dom.query_selector("body").unwrap().unwrap();
        let mut styles = HashMap::new();

        styles.insert(
            dom.query_selector("#ico").unwrap().unwrap(),
            MarkdownStyle {
                display_inline_block: true,
                inline_block_has_box_spacing: true,
                ..MarkdownStyle::default()
            },
        );
        styles.insert(
            dom.query_selector("#sr1").unwrap().unwrap(),
            MarkdownStyle {
                display_inline: true,
                out_of_flow_positioned: true,
                visually_clipped: true,
                ..MarkdownStyle::default()
            },
        );
        styles.insert(
            dom.query_selector("#meas").unwrap().unwrap(),
            MarkdownStyle {
                visually_clipped: true,
                ..MarkdownStyle::default()
            },
        );
        styles.insert(
            dom.query_selector("#sr2").unwrap().unwrap(),
            MarkdownStyle {
                display_inline: true,
                out_of_flow_positioned: true,
                visually_clipped: true,
                ..MarkdownStyle::default()
            },
        );

        let view = dom.read_view();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md_dom = MarkdownDom::new(&live, &styles, &roots, Some(doc_el), Some(body_el));
        let md = Converter::new(Options::default()).convert(&md_dom, doc);
        assert!(
            md.contains("[*NAVER* Login](https://login.example/)"),
            "inline-block with box spacing must separate adjacent text: {md}"
        );
        assert!(
            !md.contains("↦") && !md.contains("(external)") && !md.contains("Duplicate Header"),
            "clip-path:inset(50%) and zero-height aria-hidden measure rows must be suppressed: {md}"
        );
        assert!(
            md.contains("| Col |\n| --- |\n| Val |"),
            "table must stay clean after suppressing hidden markers and measure row: {md}"
        );
    }

    #[tokio::test]
    async fn closed_popover_is_hidden_and_show_popover_reveals_it() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><body>\
            <div id='menu' popover='auto'><a href='/p'>Closed Menu Item</a></div>\
            <div id='openpop' popover='manual'>Open Popover Text</div>\
            <main><h1>Visible Heading</h1></main>\
            <script>document.getElementById('openpop').showPopover();</script>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            !md.contains("Closed Menu Item"),
            "closed [popover] must be hidden by UA display:none: {md}"
        );
        assert!(
            md.contains("Open Popover Text") && md.contains("Visible Heading"),
            "showPopover() must match :popover-open and remain visible: {md}"
        );
    }

    #[tokio::test]
    async fn text_plain_document_exports_unwrapped_markdown_body() {
        let mut page = crate::page::tests::test_page();
        page.navigate("data:text/plain,RFC%209110%0A%0A1.%20Introduction%0APlain%20text%20body.")
            .await
            .unwrap();
        assert_eq!(page.content_type(), "text/plain");
        let md = page.export_rendered_markdown(None);
        assert_eq!(
            md, "RFC 9110\n\n1. Introduction\nPlain text body.",
            "text/plain document must not be wrapped in code fences: {md}"
        );
    }

    #[tokio::test]
    async fn closed_details_and_nav_dropdown_visibility() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            details:not([open]) > *:not(summary) { display: none !important; }\
            .dropdown-menu { display: none; }\
            .spaced { margin-left: 5px; }\
            </style></head><body>\
            <header>\
                <details><summary>Products</summary><div><a href='/nav-sub'>Header Menu Item</a></div></details>\
            </header>\
            <nav>\
                <div class='dropdown-menu'>\
                    <ul><li><a href='/special'>Collapsed Nav Dropdown</a></li></ul>\
                </div>\
                <div style='display:none'>Inline Hidden Nav</div>\
            </nav>\
            <main>\
                <p><small>$</small><b class='spaced'>10</b><span>.90</span></p>\
                <details><summary>Expand README</summary><p>Closed details prose</p><div hidden>Secret Hidden Block</div></details>\
                <details><summary aria-haspopup='menu'>Code</summary><div>Clone HTTPS Popup</div></details>\
                <div hidden style='display:block'>Revealed Hidden Attr</div>\
                <p><span style='content-visibility:hidden'>Inline CV Text</span></p>\
            </main>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("\\$**10**.90") || md.contains("$**10**.90"),
            "inline element with margin must not split compound price scalar: {md}"
        );
        assert!(
            md.contains("Closed details prose"),
            "closed <details> children in content context must remain in Markdown: {md}"
        );
        assert!(
            md.contains("Revealed Hidden Attr"),
            "author display:block must override [hidden] presentational hint: {md}"
        );
        assert!(
            md.contains("Inline CV Text"),
            "content-visibility:hidden does not apply to inline flow boxes: {md}"
        );
        assert!(
            !md.contains("Header Menu Item")
                && !md.contains("Collapsed Nav Dropdown")
                && !md.contains("Clone HTTPS Popup")
                && !md.contains("Inline Hidden Nav")
                && !md.contains("Secret Hidden Block"),
            "navigation dropdowns, popup menus, inline display:none, and [hidden] must stay suppressed: {md}"
        );
    }

    #[tokio::test]
    async fn shadow_slot_siblings_root_veil_revert_and_aria_hidden_svg_use() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html style='visibility:hidden'><head><style>\
            .reverted { visibility: hidden; }\
            .reverted { visibility: revert; }\
            @layer base { .layered { visibility: hidden; } .layered { visibility: revert-layer; } }\
            </style></head><body>\
            <svg aria-hidden='true' viewBox='0 0 20 20'><path id='q' d='M0 0'/><use href='#q'/></svg>\
            <div id='host'><span slot='b'>Second</span><span>Unslotted</span><span slot='a'>First</span><span slot='a'>Uno</span></div>\
            <p class='reverted'>Origin revert text</p>\
            <p class='layered'>Layer revert text</p>\
            <p style='visibility:var(--missing)'>IACVT veil text</p>\
            <p style='visibility:hidden'>Explicitly hidden duplicate</p>\
            <script>\
                const h = document.getElementById('host');\
                const sr = h.attachShadow({ mode: 'open' });\
                sr.innerHTML = '<slot name=\"a\">Fallback</slot> | <slot name=\"b\"></slot>';\
            </script>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            !md.contains("<span id=\"q\">"),
            "aria-hidden SVG <use href='#q'> must not emit HTML fragment anchor: {md}"
        );
        assert!(
            md.contains("First") && md.contains("Uno") && md.contains("Second"),
            "multiple slotted siblings must traverse via flat-tree next_sibling: {md}"
        );
        assert!(
            !md.contains("Unslotted") && !md.contains("Fallback"),
            "unslotted light DOM and replaced slot fallback must not leak: {md}"
        );
        assert!(
            md.contains("Origin revert text")
                && md.contains("Layer revert text")
                && md.contains("IACVT veil text")
                && !md.contains("Explicitly hidden duplicate"),
            "visibility revert/revert-layer/IACVT must inherit root veil cleanly: {md}"
        );
    }

    #[tokio::test]
    async fn custom_elements_defined_inline_flex_margins_and_opacity_zero_aria_hidden() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            x-panel { display: none; }\
            x-panel:defined { display: block; }\
            x-unreg:not(:defined) { display: none; }\
            .permalink { opacity: 0; }\
            .chip { display: inline-flex; }\
            .gap-left { display: inline-block; margin-left: 6px; }\
            </style></head><body>\
            <h3><a class='permalink' href='#sec' aria-hidden='true'>#</a>Server-side search</h3>\
            <p id='sec'><span>or 9 x</span><b class='gap-left'>$1.21</b>.</p>\
            <p>Badge: <span class='chip'><span>Alpha</span><span>Beta</span></span> end</p>\
            <x-panel>Upgraded Content</x-panel>\
            <x-unreg>Unupgraded Skeleton</x-unreg>\
            <iframe srcdoc='<p><span>Frame</span> <b>Inline</b></p>'></iframe>\
            <script>\
                customElements.define('x-panel', class extends HTMLElement {});\
            </script>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("### Server-side search") && !md.contains("[\\#]"),
            "opacity:0 + aria-hidden permalink must not pollute heading: {md}"
        );
        assert!(
            md.contains("or 9 x **\\$1.21**."),
            "margin-left on inline <b> must separate words without trailing gap before '.': {md}"
        );
        assert!(
            md.contains("Badge: Alpha Beta end"),
            "inline-flex stays inline-level while spacing its flex-row children: {md}"
        );
        assert!(
            md.contains("Upgraded Content") && !md.contains("Unupgraded Skeleton"),
            ":defined / :not(:defined) must reflect customElements.define: {md}"
        );
        assert!(
            md.contains("Frame **Inline**"),
            "uncascaded iframe subdocuments must keep inline spans inline: {md}"
        );
    }

    #[tokio::test]
    async fn ancestor_inline_display_none_and_hidden_suppress_tabpanel_disclosures() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html style='visibility:hidden'><head><style>\
            body { visibility: visible; }\
            .inactive-tab { display: none; }\
            </style></head><body>\
            <main>\
                <div class='demo-box'>\
                    <table><colgroup><col><col></colgroup><thead><tr><th>Name</th><th>Salary</th></tr></thead></table>\
                    <table><colgroup><col><col></colgroup><tbody><tr><td>Jane</td><td>23000</td></tr></tbody></table>\
                    <div class='code-drawer' style='display: none'>\
                        <div class='tabs'><div role='tabpanel'><pre><code>const leakedDemoSource = 1;</code></pre></div></div>\
                    </div>\
                </div>\
                <div role='tabpanel' hidden>Hidden Attribute Tab</div>\
                <button aria-expanded='false' aria-controls='suppressed-panel'>Toggle</button>\
                <section id='suppressed-panel' style='display:none'>Inline Suppressed Controlled</section>\
                <div class='inactive-tab' role='tabpanel'>Stylesheet Tab Prose</div>\
            </main>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("| Name | Salary |\n| --- | --- |\n| Jane | 23000 |"),
            "split header/body tables with colgroup under root visibility veil must join into GFM pipe table: {md}"
        );
        assert!(
            !md.contains("leakedDemoSource")
                && !md.contains("Hidden Attribute Tab")
                && !md.contains("Inline Suppressed Controlled"),
            "inline display:none on ancestor or [hidden] must suppress disclosure unveiling: {md}"
        );
        assert!(
            md.contains("Stylesheet Tab Prose"),
            "CSS-class-only tabpanel without author suppression remains unveiled: {md}"
        );
    }

    #[tokio::test]
    async fn flex_item_blockification_and_visually_clipped_duplicate_label_dedup() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .vh { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0, 0, 0, 0); }\
            </style></head><body>\
            <div style='display:flex'><a id='fx' href='https://example.test/x'><span>A</span> B</a></div>\
            <p><a href='https://example.test/products' title='Explore products'>Explore products<span class='vh'> Explore products</span></a></p>\
            <p><a href='https://example.test/rust'>Read more<span class='vh'> about Rust 2.0</span></a></p>\
            <p><a href='https://example.test/search'><svg aria-hidden='true'></svg><span class='vh'>Search</span></a></p>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let disp = page.evaluate("getComputedStyle(document.getElementById('fx')).display");
        assert_eq!(
            disp,
            serde_json::json!("block"),
            "flex child anchor must blockify in CSSOM"
        );
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("[A B](https://example.test/x)"),
            "flex child anchor must keep authored inline flow inside Markdown link: {md}"
        );
        assert!(
            md.contains("[Explore products](https://example.test/products \"Explore products\")")
                && !md.contains("Explore products Explore products"),
            "1px visually-clipped duplicate label inside link must be deduplicated: {md}"
        );
        assert!(
            md.contains("[Read more about Rust 2.0](https://example.test/rust)"),
            "non-duplicate visually-clipped disambiguating suffix must be preserved: {md}"
        );
        assert!(
            md.contains("[Search](https://example.test/search)"),
            "icon-only link must preserve visually-clipped accessible name: {md}"
        );
    }
}
