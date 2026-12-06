//! CSS-computed visibility, disclosure-root preservation, and layout-boundary
//! wrapper (`MarkdownDom`) over `LiveDom` — aligned with Moli's `visibility.rs`.

use std::collections::{HashMap, HashSet};

use diting_dom::NodeId;
use diting_html2md::{Dom, NodeKind};
use diting_js::MarkdownStyle;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VisibilityMode {
    Normal,
    RootVeil,
    DisclosureVeil,
    Hidden,
}

/// Read-only visibility and layout-boundary wrapper over a `Dom<NodeId = NodeId>`.
pub(super) struct MarkdownDom<'a, D: Dom<NodeId = NodeId>> {
    dom: &'a D,
    parent_map: HashMap<NodeId, NodeId>,
    suppressed: HashSet<NodeId>,
    invisible: HashSet<NodeId>,
    blocks: HashSet<NodeId>,
    inline_boundaries: HashSet<NodeId>,
    superscripts: HashSet<NodeId>,
    subscripts: HashSet<NodeId>,
    fragment_links: bool,
}

impl<'a, D: Dom<NodeId = NodeId>> MarkdownDom<'a, D> {
    pub(super) fn new(
        dom: &'a D,
        styles: &HashMap<NodeId, MarkdownStyle>,
        roots: &[NodeId],
        document_element: Option<NodeId>,
        body: Option<NodeId>,
    ) -> Self {
        let mut parent_map = HashMap::new();
        let mut order = Vec::new();
        let mut visited = HashSet::new();
        let mut stack = Vec::new();
        for &r in roots.iter().rev() {
            stack.push(r);
        }
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            if matches!(dom.node_kind(id), NodeKind::Element(_)) {
                order.push(id);
            }
            let kids: Vec<NodeId> = dom.children(id).collect();
            for &kid in &kids {
                parent_map.entry(kid).or_insert(id);
            }
            for kid in kids.into_iter().rev() {
                stack.push(kid);
            }
        }

        let document_visibility_is_hidden = order.iter().any(|&node| {
            (Some(node) == document_element || Some(node) == body)
                && styles
                    .get(&node)
                    .is_some_and(|s| s.visibility_hidden || s.visibility_collapse)
        });
        let fragment_links = order.iter().any(|&node| {
            dom.attribute(node, "href").is_some_and(|href| {
                href.strip_prefix('#')
                    .is_some_and(|fragment| !fragment.is_empty())
            })
        });

        let mut targets = HashMap::new();
        for &node in &order {
            if let Some(id) = dom.attribute(node, "id") {
                targets.entry(id).or_insert(node);
            }
        }
        let mut disclosures = HashSet::new();
        let mut disclosure_triggers = HashSet::new();
        for &node in &order {
            let is_collapse_toggle = dom
                .attribute(node, "data-bs-toggle")
                .or_else(|| dom.attribute(node, "data-toggle"))
                .is_some_and(|v| v.eq_ignore_ascii_case("collapse"));
            if (dom.attribute(node, "aria-expanded").is_some()
                || dom
                    .attribute(node, "role")
                    .is_some_and(|role| has_role(role, "tab"))
                || is_collapse_toggle)
                && !dom.attribute(node, "aria-haspopup").is_some_and(has_popup)
            {
                if let Some(controlled) = dom.attribute(node, "aria-controls") {
                    let mut matched_any = false;
                    for id in controlled.split_ascii_whitespace() {
                        if target_is_disclosure(dom, &parent_map, &targets, id) {
                            disclosures.insert(id);
                            matched_any = true;
                        }
                    }
                    if matched_any && eligible_css_disclosure(dom, &parent_map, node) {
                        disclosure_triggers.insert(node);
                    }
                }
                if is_collapse_toggle {
                    if let Some(sel) = dom
                        .attribute(node, "data-bs-target")
                        .or_else(|| dom.attribute(node, "data-target"))
                        .and_then(|s| s.trim().strip_prefix('#'))
                        .filter(|s| !s.is_empty())
                    {
                        if targets
                            .get(sel)
                            .is_some_and(|&t| eligible_css_disclosure(dom, &parent_map, t))
                        {
                            disclosures.insert(sel);
                            if eligible_css_disclosure(dom, &parent_map, node) {
                                disclosure_triggers.insert(node);
                            }
                        }
                    }
                }
            }
        }
        let mut disclosure_roots: HashSet<NodeId> = disclosures
            .iter()
            .filter_map(|id| targets.get(id).copied())
            .chain(disclosure_triggers)
            .collect();
        disclosure_roots.extend(order.iter().copied().filter(|&node| {
            let panel = dom
                .attribute(node, "role")
                .is_some_and(|role| has_role(role, "tabpanel"));
            let searchable = dom
                .attribute(node, "hidden")
                .is_some_and(|value| value.eq_ignore_ascii_case("until-found"));
            if (panel || searchable) && content_context(dom, &parent_map, node) {
                return true;
            }
            if !eligible_css_disclosure(dom, &parent_map, node) {
                return false;
            }
            // Native `<details>` disclosure children hidden by author stylesheets
            // (`details:not([open]) > *:not(summary) { display: none }`).
            if parent_map
                .get(&node)
                .is_some_and(|&p| dom.node_kind(p) == NodeKind::Element("details"))
                && dom.node_kind(node) != NodeKind::Element("summary")
            {
                return true;
            }
            // Stylesheet-collapsed site navigation dropdowns / description bars.
            is_nav_dropdown_disclosure(dom, &parent_map, node)
        }));

        let hidden_nodes: HashSet<NodeId> = order
            .iter()
            .copied()
            .filter(|&node| {
                !disclosure_roots.contains(&node)
                    && styles
                        .get(&node)
                        .is_some_and(|s| s.display_none || s.hides_contents)
            })
            .collect();
        let mut disclosure_paths = HashSet::new();
        for &target in &disclosure_roots {
            let mut chain = Vec::new();
            let mut current = parent_map.get(&target).copied();
            while let Some(node) = current {
                chain.push(node);
                current = parent_map.get(&node).copied();
            }
            if let Some(last_hidden) = chain.iter().rposition(|node| hidden_nodes.contains(node)) {
                disclosure_paths.extend(chain.into_iter().take(last_hidden + 1));
            }
        }

        let mut suppressed = HashSet::new();
        let mut invisible = HashSet::new();
        let mut blocks = HashSet::new();
        let mut inline_boundaries = HashSet::new();
        let mut superscripts = HashSet::new();
        let mut subscripts = HashSet::new();
        let mut visibility_modes = HashMap::new();
        let mut source_regions = HashSet::new();
        let mut hidden_contents = HashSet::new();
        let mut aria_hidden_nodes = HashSet::new();
        let mut in_table_cell = HashSet::new();

        for &node in &order {
            let values = styles.get(&node).copied().unwrap_or_default();
            let parent = parent_map.get(&node).copied();
            let in_source = parent.is_some_and(|p| source_regions.contains(&p));
            let disclosure_root = disclosure_roots.contains(&node);
            let disclosure_path = disclosure_paths.contains(&node);
            let is_aria_hidden = dom
                .attribute(node, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
                || parent.is_some_and(|p| aria_hidden_nodes.contains(&p));
            if is_aria_hidden {
                aria_hidden_nodes.insert(node);
            }
            let is_cell_self = matches!(dom.node_kind(node), NodeKind::Element("td" | "th"))
                || dom
                    .attribute(node, "role")
                    .is_some_and(|r| matches!(r.trim(), "cell" | "columnheader" | "gridcell"));
            let inside_cell = parent.is_some_and(|p| in_table_cell.contains(&p))
                && !matches!(dom.node_kind(node), NodeKind::Element("table"));
            if is_cell_self || inside_cell {
                in_table_cell.insert(node);
            }

            let hides_contents =
                values.hides_contents && !in_source && !disclosure_root && !disclosure_path;
            if hides_contents {
                hidden_contents.insert(node);
                invisible.insert(node);
            }
            let parent_is_disclosure_path = parent.is_some_and(|p| disclosure_paths.contains(&p));
            if disclosure_path {
                invisible.insert(node);
            }

            let document_root = Some(node) == document_element || Some(node) == body;
            let parent_visibility = parent
                .and_then(|p| visibility_modes.get(&p).copied())
                .unwrap_or(VisibilityMode::Normal);
            let is_vis_hidden = values.visibility_hidden || values.visibility_collapse;
            let visibility_mode = if in_source {
                VisibilityMode::Normal
            } else if document_root && document_visibility_is_hidden && is_vis_hidden {
                VisibilityMode::RootVeil
            } else if disclosure_root && is_vis_hidden {
                VisibilityMode::DisclosureVeil
            } else if !values.own_visibility {
                parent_visibility
            } else if is_vis_hidden {
                VisibilityMode::Hidden
            } else {
                VisibilityMode::Normal
            };
            visibility_modes.insert(node, visibility_mode);

            let collapsed_table_part = values.visibility_collapse
                && matches!(
                    dom.node_kind(node),
                    NodeKind::Element("tr" | "thead" | "tbody" | "tfoot")
                );
            let aria_and_visually_hidden =
                values.visually_clipped && (is_aria_hidden || inside_cell);
            if collapsed_table_part
                || ((values.display_none || aria_and_visually_hidden)
                    && !in_source
                    && !disclosure_root
                    && !disclosure_path)
                || (parent_is_disclosure_path && !disclosure_root && !disclosure_path)
                || (parent.is_some_and(|p| suppressed.contains(&p) || hidden_contents.contains(&p))
                    && !disclosure_root
                    && !disclosure_path)
            {
                suppressed.insert(node);
            }

            if !suppressed.contains(&node)
                && !hides_contents
                && visibility_mode != VisibilityMode::Hidden
                && (in_source || matches!(dom.node_kind(node), NodeKind::Element("pre")))
            {
                source_regions.insert(node);
            }

            let parent_style = parent.and_then(|p| styles.get(&p).copied());
            let parent_item_block = parent_style.and_then(|ps| {
                if ps.display_flex_col || ps.display_grid {
                    Some(true)
                } else if ps.display_flex_row || ps.display_inline_grid {
                    Some(false)
                } else {
                    None
                }
            });
            let out_of_flow =
                values.out_of_flow_positioned || (parent_item_block.is_none() && values.floated);
            let item_block = if values.out_of_flow_positioned {
                None
            } else {
                parent_item_block
            };
            if let Some(block) = item_block {
                if block {
                    blocks.insert(node);
                } else {
                    inline_boundaries.insert(node);
                }
            } else if !out_of_flow && !values.display_none && !values.display_inline {
                if values.display_inline_block {
                    if values.inline_block_has_box_spacing
                        || matches!(
                            dom.node_kind(node),
                            NodeKind::Element("input" | "textarea" | "select" | "button")
                        )
                    {
                        inline_boundaries.insert(node);
                    }
                } else {
                    blocks.insert(node);
                }
            }

            if matches!(dom.node_kind(node), NodeKind::Element("span")) {
                if values.is_sup {
                    superscripts.insert(node);
                } else if values.is_sub {
                    subscripts.insert(node);
                }
            }

            if visibility_mode == VisibilityMode::Hidden && !disclosure_root && !disclosure_path {
                invisible.insert(node);
            }
        }

        let mut visible_subtrees = HashSet::new();
        for &node in order.iter().rev() {
            if suppressed.contains(&node) {
                continue;
            }
            if !invisible.contains(&node) || visible_subtrees.contains(&node) {
                if let Some(&parent) = parent_map.get(&node) {
                    visible_subtrees.insert(parent);
                }
            } else if matches!(
                dom.node_kind(node),
                NodeKind::Element("table" | "ul" | "ol" | "dl")
            ) {
                suppressed.insert(node);
            }
        }

        Self {
            dom,
            parent_map,
            suppressed,
            invisible,
            blocks,
            inline_boundaries,
            superscripts,
            subscripts,
            fragment_links,
        }
    }

    fn next_retained(&self, mut node: Option<NodeId>) -> Option<NodeId> {
        while let Some(id) = node {
            if !self.suppressed.contains(&id) {
                return Some(id);
            }
            node = self.dom.next_sibling(id);
        }
        None
    }
}

fn content_context<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    mut node: NodeId,
) -> bool {
    loop {
        if matches!(
            dom.node_kind(node),
            NodeKind::Element("nav" | "header" | "footer" | "dialog")
        ) || dom.attribute(node, "popover").is_some()
            || dom.attribute(node, "role").is_some_and(|role| {
                [
                    "navigation",
                    "banner",
                    "contentinfo",
                    "menu",
                    "dialog",
                    "alertdialog",
                ]
                .iter()
                .any(|excluded| has_role(role, excluded))
            })
        {
            return false;
        }
        let Some(&parent) = parent_map.get(&node) else {
            return true;
        };
        node = parent;
    }
}

fn target_is_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    targets: &HashMap<&str, NodeId>,
    id: &str,
) -> bool {
    targets.get(id).is_some_and(|&target| {
        content_context(dom, parent_map, target)
            && (matches!(
                dom.node_kind(dom_node(target)),
                NodeKind::Element("section" | "article" | "details")
            ) || dom.attribute(target, "role").is_some_and(|role| {
                ["tabpanel", "region"]
                    .iter()
                    .any(|value| has_role(role, value))
            }) || (dom.node_kind(dom_node(target)) == NodeKind::Element("div")
                && eligible_css_disclosure(dom, parent_map, target)
                && dom.attribute(target, "class").is_some_and(|cls| {
                    cls.split_ascii_whitespace().any(|t| {
                        t.eq_ignore_ascii_case("collapse")
                            || t.contains("description")
                            || t.contains("accordion")
                            || t.contains("disclosure")
                    })
                })))
    })
}

fn has_inline_display_none(style: &str) -> bool {
    let mut display = None;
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
        if !display.is_some_and(|(_, prev_imp)| prev_imp && !important) {
            display = Some((clean == "none", important));
        }
    }
    display.is_some_and(|(is_none, _)| is_none)
}

/// True when `node` has no explicit author suppression (`[hidden]`,
/// `[aria-hidden="true"]`, `[popover]`, `dialog`, table cell, or inline
/// `style="display:none"`).
fn eligible_css_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    node: NodeId,
) -> bool {
    if dom
        .attribute(node, "style")
        .is_some_and(has_inline_display_none)
    {
        return false;
    }
    if matches!(
        dom.node_kind(node),
        NodeKind::Element("script" | "style" | "template" | "noscript" | "svg")
    ) {
        return false;
    }
    let mut cur = node;
    loop {
        if dom
            .attribute(cur, "hidden")
            .is_some_and(|v| !v.eq_ignore_ascii_case("until-found"))
            || dom
                .attribute(cur, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            || dom.attribute(cur, "popover").is_some()
            || dom
                .attribute(cur, "aria-modal")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            || matches!(
                dom.node_kind(cur),
                NodeKind::Element("dialog" | "table" | "td" | "th" | "template" | "noscript")
            )
            || dom
                .attribute(cur, "role")
                .is_some_and(|r| has_role(r, "dialog") || has_role(r, "alertdialog"))
        {
            return false;
        }
        let Some(&p) = parent_map.get(&cur) else {
            return true;
        };
        cur = p;
    }
}

fn in_navigation_landmark<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    mut node: NodeId,
) -> bool {
    loop {
        if matches!(dom.node_kind(node), NodeKind::Element("nav" | "header"))
            || dom.attribute(node, "role").is_some_and(|r| {
                has_role(r, "navigation") || has_role(r, "banner") || has_role(r, "menubar")
            })
        {
            return true;
        }
        let Some(&p) = parent_map.get(&node) else {
            return false;
        };
        node = p;
    }
}

fn is_nav_dropdown_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    node: NodeId,
) -> bool {
    if dom
        .attribute(node, "id")
        .is_some_and(|id| id.eq_ignore_ascii_case("site-description"))
    {
        return true;
    }
    let cls = dom.attribute(node, "class").unwrap_or_default();
    if cls.split_ascii_whitespace().any(|t| {
        matches!(
            t,
            "vector-dropdown-content"
                | "vector-menu-content"
                | "dropdown-menu"
                | "dropdown-contents"
                | "editbar"
        )
    }) {
        return true;
    }
    if !in_navigation_landmark(dom, parent_map, node) {
        return false;
    }
    dom.attribute(node, "role")
        .is_some_and(|r| has_role(r, "menu"))
        || cls.split_ascii_whitespace().any(|t| {
            matches!(
                t,
                "dropdown-content" | "sub-menu" | "submenu" | "nav-menu" | "menu-list"
            )
        })
}

fn dom_node(id: NodeId) -> NodeId {
    id
}

fn has_popup(value: &str) -> bool {
    ["true", "menu", "listbox", "tree", "grid", "dialog"]
        .iter()
        .any(|popup| value.eq_ignore_ascii_case(popup))
}

fn has_role(value: &str, expected: &str) -> bool {
    value
        .split_ascii_whitespace()
        .any(|token| token.eq_ignore_ascii_case(expected))
}

impl<D: Dom<NodeId = NodeId>> Dom for MarkdownDom<'_, D> {
    type NodeId = NodeId;

    fn node_kind(&self, node: Self::NodeId) -> NodeKind<'_> {
        if self.suppressed.contains(&node) {
            return NodeKind::Other;
        }
        let kind = self.dom.node_kind(node);
        if self.invisible.contains(&node)
            && !matches!(
                kind,
                NodeKind::Element(
                    "table"
                        | "thead"
                        | "tbody"
                        | "tfoot"
                        | "tr"
                        | "td"
                        | "th"
                        | "caption"
                        | "ul"
                        | "ol"
                        | "li"
                        | "dl"
                        | "dt"
                        | "dd"
                )
            )
        {
            return NodeKind::Document;
        }
        if matches!(kind, NodeKind::Text(_))
            && self
                .parent_map
                .get(&node)
                .is_some_and(|parent| self.invisible.contains(parent))
        {
            return NodeKind::Other;
        }
        if self.superscripts.contains(&node) {
            return NodeKind::Element("sup");
        }
        if self.subscripts.contains(&node) {
            return NodeKind::Element("sub");
        }
        kind
    }

    fn first_child(&self, node: Self::NodeId) -> Option<Self::NodeId> {
        self.next_retained(self.dom.first_child(node))
    }

    fn next_sibling(&self, node: Self::NodeId) -> Option<Self::NodeId> {
        self.next_retained(self.dom.next_sibling(node))
    }

    fn children(&self, node: Self::NodeId) -> impl Iterator<Item = Self::NodeId> {
        self.dom
            .children(node)
            .filter(|id| !self.suppressed.contains(id))
    }

    fn attribute(&self, node: Self::NodeId, name: &str) -> Option<&str> {
        self.dom.attribute(node, name)
    }

    fn control_value(&self, node: Self::NodeId) -> Option<&str> {
        self.dom.control_value(node)
    }

    fn has_block_layout(&self, node: Self::NodeId) -> bool {
        self.blocks.contains(&node)
    }

    fn has_text_boundary(&self, node: Self::NodeId) -> bool {
        self.inline_boundaries.contains(&node)
    }

    fn may_have_fragment_links(&self) -> bool {
        self.fragment_links
    }
}
