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

            let mut parts = Vec::new();
            if let Some(style_map) = styles.as_ref() {
                let md_dom = super::markdown_visibility::MarkdownDom::new(
                    &live, style_map, &roots, doc_el, body_el,
                );
                for root in roots {
                    let md = Converter::new(Options::default()).convert(&md_dom, root);
                    if !md.is_empty() {
                        parts.push(md);
                    }
                }
            } else {
                for root in roots {
                    let md = Converter::new(Options::default()).convert(&live, root);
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

struct LiveDom<'a> {
    view: &'a DomReadView<'a>,
    frame_map: &'a HashMap<NodeId, EmbeddedDoc>,
    has_shadow_roots: bool,
    projection: RefCell<HashMap<NodeId, Option<Rc<[NodeId]>>>>,
    resolved_urls: HashMap<(NodeId, &'static str), String>,
}

impl<'a> LiveDom<'a> {
    fn new(
        view: &'a DomReadView<'a>,
        frame_map: &'a HashMap<NodeId, EmbeddedDoc>,
        root_base: Option<&Url>,
        roots: &[NodeId],
    ) -> Self {
        let mut resolved_urls = HashMap::new();
        let mut visited_docs = HashSet::new();
        let mut visited_nodes = HashSet::new();
        let limit = view.node_slot_count().saturating_mul(2).max(64);
        for &root in roots {
            collect_resolved_urls(
                view,
                frame_map,
                root,
                root_base,
                &mut visited_docs,
                &mut visited_nodes,
                &mut resolved_urls,
                limit,
            );
        }
        Self {
            view,
            frame_map,
            has_shadow_roots: view.has_shadow_roots(),
            projection: RefCell::new(HashMap::new()),
            resolved_urls,
        }
    }

    fn assigned_children(&self, slot: NodeId) -> Option<Rc<[NodeId]>> {
        if let Some(cached) = self.projection.borrow().get(&slot) {
            return cached.clone();
        }
        let assigned = self.view.assigned_nodes(slot)?;
        let result: Option<Rc<[NodeId]>> = (!assigned.is_empty()).then(|| assigned.into());
        self.projection.borrow_mut().insert(slot, result.clone());
        result
    }

    fn is_hidden_in_cell(&self, node: NodeId) -> bool {
        let Some(n) = self.view.get(node) else {
            return false;
        };
        let has_hidden_marker = n.get_attribute("hidden").is_some()
            || n.get_attribute("style")
                .is_some_and(has_display_none_inline)
            || n.get_attribute("class").is_some_and(has_sr_only_class);
        if !has_hidden_marker {
            return false;
        }
        let mut cur = n.parent;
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
            cur = pn.parent;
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

fn has_sr_only_class(cls: &str) -> bool {
    cls.split_whitespace().any(|tok| {
        let low = tok.to_ascii_lowercase();
        matches!(
            low.as_str(),
            "sr-only"
                | "visually-hidden"
                | "visuallyhidden"
                | "cdk-visually-hidden"
                | "a11y-hidden"
                | "screen-reader-only"
                | "screenreaderonly"
        ) || low.ends_with("-visuallyhidden")
            || low.ends_with("_visuallyhidden")
            || low.ends_with("screenreaderonly")
            || low.ends_with("screen-reader-only")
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

#[allow(clippy::too_many_arguments)]
fn collect_resolved_urls(
    view: &DomReadView<'_>,
    frame_map: &HashMap<NodeId, EmbeddedDoc>,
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
                let Some(node) = view.get(id) else {
                    continue;
                };
                let cur_base = base_stack.last().and_then(|b| b.as_ref());

                if let NodeData::Element { name, .. } = &node.data {
                    let tag = name.local.as_str();
                    for attr_name in resource_url_attributes(tag) {
                        if let Some(raw) = node.get_attribute(attr_name) {
                            let resolved = if attr_name == "srcset" || attr_name == "data-srcset" {
                                resolve_srcset_against(raw, cur_base)
                            } else {
                                resolve_url_against(raw, cur_base)
                            };
                            if let Some(abs) = resolved {
                                out.insert((id, attr_name), abs);
                            }
                        }
                    }

                    if let Some(embedded) = frame_map.get(&id) {
                        if visited_docs.insert(embedded.doc_node) {
                            let child_base = Url::parse(&embedded.base_url)
                                .ok()
                                .or_else(|| cur_base.and_then(|b| b.join(&embedded.base_url).ok()))
                                .or_else(|| cur_base.cloned());
                            base_stack.push(child_base);
                            stack.push(Step::PopBase);
                            stack.push(Step::Visit(embedded.doc_node));
                        }
                        continue;
                    }

                    if let Some(shadow_root) = view.shadow_root(id) {
                        stack.push(Step::Visit(shadow_root));
                    }
                }

                let mut kids = Vec::new();
                let mut c = node.first_child;
                while let Some(cid) = c {
                    if kids.len() > limit {
                        break;
                    }
                    kids.push(cid);
                    c = view.get(cid).and_then(|n| n.next_sibling);
                }
                for cid in kids.into_iter().rev() {
                    stack.push(Step::Visit(cid));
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
        self.view.get(node)?.next_sibling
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
    fn aria_split_dom_presentation_table_renders_as_markdown_pipe_table() {
        let html = r#"<!doctype html><html><body>
            <div role="grid">
                <table role="presentation">
                    <thead>
                        <tr role="row">
                            <th role="columnheader">Order ID</th>
                            <th role="columnheader">Customer</th>
                            <th role="columnheader">Country</th>
                        </tr>
                    </thead>
                </table>
                <table role="presentation">
                    <tbody>
                        <tr role="row">
                            <td role="gridcell">10248</td>
                            <td role="gridcell">Paul Henriot</td>
                            <td role="gridcell">France</td>
                        </tr>
                    </tbody>
                </table>
            </div>
            <table role="presentation">
                <tbody><tr><td>Layout A</td><td>Layout B</td></tr></tbody>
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
            md.contains(
                "| Order ID | Customer | Country |\n| --- | --- | --- |\n| 10248 | Paul Henriot | France |"
            ),
            "ARIA split-DOM header+body grid must merge into one GFM pipe table: {md}"
        );
        assert!(
            !md.contains("| Layout A | Layout B |"),
            "plain layout table with role=presentation must stay flattened: {md}"
        );
    }

    #[test]
    fn commonmark_escaping_preserves_decimals_hashes_and_signed_numbers() {
        let html = r#"<!doctype html><html><body>
            <p>#0 - Option 1</p>
            <p># Real hash heading text</p>
            <p>3.9</p>
            <p>2.22.0</p>
            <p>1. Ordered lookalike</p>
            <p>-5</p>
            <p>+1</p>
            <table>
                <thead><tr><th>Version</th><th>Protein</th></tr></thead>
                <tbody><tr><td>2.22.0</td><td>3.9</td></tr></tbody>
            </table>
        </body></html>"#;
        let dom = parse_html(html);
        let view = dom.read_view();
        let doc = view.document();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);
        assert!(md.contains("#0 - Option 1"), "must not escape #0: {md}");
        assert!(
            md.contains("\\# Real hash heading text"),
            "must escape ATX heading lookalike: {md}"
        );
        assert!(md.contains("3.9") && !md.contains("3\\.9"), "decimal: {md}");
        assert!(
            md.contains("2.22.0") && !md.contains("2\\.22.0"),
            "semver: {md}"
        );
        assert!(
            md.contains("1\\. Ordered lookalike"),
            "must escape ordered list lookalike: {md}"
        );
        assert!(
            md.contains("-5") && md.contains("+1"),
            "signed numbers: {md}"
        );
        assert!(
            md.contains("| 2.22.0 | 3.9 |"),
            "table cells must keep unescaped decimals: {md}"
        );
    }

    #[test]
    fn aria_hidden_subtree_icon_buttons_and_heading_anchors() {
        let html = r##"<!doctype html><html><body>
            <a href="#basic">Jump to Basic</a>
            <h3 id="basic">Basic</h3>
            <div>
                <button aria-label="authorization button unlocked"><svg aria-hidden="true"></svg></button>
                <button>Visible Button</button>
            </div>
            <table>
                <thead>
                    <tr>
                        <th>
                            <span>Name</span>
                            <span role="button" aria-label="Resize column: Name"></span>
                            <svg role="button" aria-label="Info"></svg>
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
            md.contains("<span id=\"basic\"></span>\n\n### Basic"),
            "heading anchor span must be hoisted before ATX heading: {md}"
        );
        assert!(
            !md.contains("authorization button unlocked"),
            "icon-only button aria-label must not pollute markdown: {md}"
        );
        assert!(
            md.contains("Visible Button"),
            "visible button text must be preserved: {md}"
        );
        assert!(
            !md.contains("Resize column") && !md.contains("caret-up") && !md.contains("Info"),
            "th icon buttons and aria-hidden subtree icons must not pollute header: {md}"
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
            .vector-dropdown-content, .dropdown-menu { display: none; }\
            .spaced { margin-left: 5px; }\
            </style></head><body>\
            <nav>\
                <div class='vector-dropdown-content'>\
                    <ul><li><a href='/special'>What links here</a></li></ul>\
                </div>\
                <div style='display:none'>Inline Hidden Nav</div>\
            </nav>\
            <main>\
                <p><small>$</small><b class='spaced'>10</b><span>.90</span></p>\
                <details><summary>Expand README</summary><p>Closed details prose</p><div hidden>Hidden Attr</div></details>\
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
            "closed <details> children hidden by stylesheet must remain in Markdown: {md}"
        );
        assert!(
            md.contains("[What links here](/special)") || md.contains("What links here"),
            "stylesheet-collapsed nav dropdown links must remain in Markdown: {md}"
        );
        assert!(
            !md.contains("Inline Hidden Nav") && !md.contains("Hidden Attr"),
            "inline display:none and [hidden] must stay suppressed: {md}"
        );
    }
}
