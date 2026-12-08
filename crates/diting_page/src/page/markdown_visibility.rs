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
    leading_boundaries: HashSet<NodeId>,
    trailing_boundaries: HashSet<NodeId>,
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
            if matches!(dom.node_kind(id), NodeKind::Element(_)) || styles.contains_key(&id) {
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

        let document_visibility_is_hidden =
            [document_element, body].into_iter().flatten().any(|node| {
                styles
                    .get(&node)
                    .is_some_and(|s| s.visibility_hidden || s.visibility_collapse)
            });
        let has_unveiled_body_element = order.iter().any(|&node| {
            if Some(node) == document_element || Some(node) == body {
                return false;
            }
            if matches!(
                dom.node_kind(node),
                NodeKind::Element(
                    "head"
                        | "title"
                        | "meta"
                        | "link"
                        | "script"
                        | "style"
                        | "noscript"
                        | "template"
                )
            ) {
                return false;
            }
            let st = styles.get(&node).copied().unwrap_or_default();
            if st.display_none || st.visibility_hidden || st.visibility_collapse {
                return false;
            }
            let mut cur = parent_map.get(&node).copied();
            while let Some(anc) = cur {
                let ast = styles.get(&anc).copied().unwrap_or_default();
                if ast.display_none || ast.visibility_hidden || ast.visibility_collapse {
                    return false;
                }
                cur = parent_map.get(&anc).copied();
            }
            dom.children(node)
                .any(|c| matches!(dom.node_kind(c), NodeKind::Text(t) if !t.trim().is_empty()))
        });

        let mut targets = HashMap::new();
        for &node in &order {
            if let Some(id) = dom.attribute(node, "id") {
                targets.entry(id).or_insert(node);
            }
        }
        let mut disclosures = HashSet::new();
        for &node in &order {
            if (dom.attribute(node, "aria-expanded").is_some()
                || dom
                    .attribute(node, "role")
                    .is_some_and(|role| has_role(role, "tab")))
                && !dom.attribute(node, "aria-haspopup").is_some_and(has_popup)
            {
                if let Some(controlled) = dom.attribute(node, "aria-controls") {
                    disclosures.extend(
                        controlled
                            .split_ascii_whitespace()
                            .filter(|id| target_is_disclosure(dom, &parent_map, &targets, id)),
                    );
                }
            }
        }
        let mut disclosure_roots: HashSet<NodeId> = disclosures
            .iter()
            .filter_map(|id| targets.get(id).copied())
            .collect();
        disclosure_roots.extend(order.iter().copied().filter(|&node| {
            let panel = dom
                .attribute(node, "role")
                .is_some_and(|role| has_role(role, "tabpanel"));
            let searchable = dom
                .attribute(node, "hidden")
                .is_some_and(|value| value.eq_ignore_ascii_case("until-found"));
            if (panel || searchable)
                && content_context(dom, &parent_map, node)
                && eligible_css_disclosure(dom, &parent_map, node)
            {
                return true;
            }
            // Native HTML `<details>` disclosure content in document context
            // (excluding navigation/header landmarks and ARIA popup menus).
            if let Some(&parent) = parent_map.get(&node) {
                if dom.node_kind(parent) == NodeKind::Element("details")
                    && dom.node_kind(node) != NodeKind::Element("summary")
                    && content_context(dom, &parent_map, parent)
                    && eligible_css_disclosure(dom, &parent_map, node)
                    && !details_is_popup_menu(dom, parent)
                {
                    return true;
                }
                // Rule A: Visually-hidden semantic `<legend>` caption inside `<fieldset>`.
                if dom.node_kind(node) == NodeKind::Element("legend")
                    && dom.node_kind(parent) == NodeKind::Element("fieldset")
                    && eligible_css_disclosure(dom, &parent_map, node)
                {
                    return true;
                }
            }
            let css_hidden = styles
                .get(&node)
                .is_some_and(|s| s.display_none || s.visibility_hidden || s.visibility_collapse)
                || parent_map.get(&node).is_some_and(|p| {
                    styles.get(p).is_some_and(|s| {
                        s.display_none || s.visibility_hidden || s.visibility_collapse
                    })
                });
            if css_hidden && eligible_nav_css_disclosure(dom, &parent_map, node) {
                // Rule B: Pure-CSS checkbox-toggle disclosure (`<input type="checkbox">` +
                // sibling `<label for>` / `role="button"` + sibling navigation link container).
                if is_checkbox_toggled_nav_disclosure(dom, &parent_map, node) {
                    return true;
                }
                // Rule C: Navigation-landmark nested submenu list (`<li> > <ul>/<ol>/<menu>`
                // or `<li> > <div> > <ul>/<ol>/<menu>` inside `<nav>`/`<header>`/`menubar`).
                if is_nav_landmark_submenu_list(dom, &parent_map, node) {
                    return true;
                }
                // Rule D: Pure-CSS `:hover` / `:focus-within` ancestor/sibling-revealed
                // navigation dropdown whose ancestors are currently visible on the page.
                if is_hover_revealed_nav_disclosure(dom, &parent_map, styles, node) {
                    return true;
                }
            }
            false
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
                // Stop at an enclosing disclosure root: it already unveils its
                // subtree, so ancestors below it must not be marked as opaque
                // disclosure paths (which would suppress visible sibling links
                // inside nested submenus).
                if disclosure_roots.contains(&node) {
                    break;
                }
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
        let mut leading_boundaries = HashSet::new();
        let mut trailing_boundaries = HashSet::new();
        let mut superscripts = HashSet::new();
        let mut subscripts = HashSet::new();
        let mut visibility_modes = HashMap::new();
        let mut source_regions = HashSet::new();
        let mut hidden_contents = HashSet::new();
        let mut aria_hidden_nodes = HashSet::new();
        let mut in_table_cell = HashSet::new();
        let mut in_svg = HashSet::new();

        for &node in &order {
            let style_entry = styles.get(&node).copied();
            let has_style = style_entry.is_some();
            let values = style_entry.unwrap_or_default();
            let is_frame_host = !matches!(dom.node_kind(node), NodeKind::Element(_)) && has_style;
            let parent = {
                let mut cur = parent_map.get(&node).copied();
                while let Some(p) = cur {
                    if matches!(dom.node_kind(p), NodeKind::Element(_)) || styles.contains_key(&p) {
                        break;
                    }
                    cur = parent_map.get(&p).copied();
                }
                cur
            };
            let in_source = parent.is_some_and(|p| source_regions.contains(&p));
            let disclosure_root = disclosure_roots.contains(&node);
            let disclosure_path = disclosure_paths.contains(&node);
            let own_aria_hidden = dom
                .attribute(node, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
            let is_aria_hidden =
                own_aria_hidden || parent.is_some_and(|p| aria_hidden_nodes.contains(&p));
            if is_aria_hidden {
                aria_hidden_nodes.insert(node);
            }
            let is_cell_self = matches!(dom.node_kind(node), NodeKind::Element("td" | "th"))
                || dom.attribute(node, "role").is_some_and(|r| {
                    ["cell", "columnheader", "gridcell"]
                        .iter()
                        .any(|role| has_role(r, role))
                });
            let inside_cell = parent.is_some_and(|p| in_table_cell.contains(&p))
                && !matches!(dom.node_kind(node), NodeKind::Element("table"));
            if is_cell_self || inside_cell {
                in_table_cell.insert(node);
            }
            let is_svg_root = matches!(dom.node_kind(node), NodeKind::Element("svg"));
            let inside_svg = parent.is_some_and(|p| in_svg.contains(&p))
                && !matches!(dom.node_kind(node), NodeKind::Element("foreignobject"));
            if is_svg_root || inside_svg {
                in_svg.insert(node);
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

            let parent_visibility = parent
                .and_then(|p| visibility_modes.get(&p).copied())
                .unwrap_or(VisibilityMode::Normal);
            let is_vis_hidden = values.visibility_hidden || values.visibility_collapse;
            let is_subdoc_html = matches!(dom.node_kind(node), NodeKind::Element("html"))
                && parent.is_some_and(|p| {
                    !matches!(dom.node_kind(p), NodeKind::Element(_)) && styles.contains_key(&p)
                });
            let is_subdoc_body = matches!(dom.node_kind(node), NodeKind::Element("body"))
                && parent.is_some_and(|p| {
                    matches!(dom.node_kind(p), NodeKind::Element("html"))
                        && parent_map.get(&p).copied().is_some_and(|gp| {
                            !matches!(dom.node_kind(gp), NodeKind::Element(_))
                                && styles.contains_key(&gp)
                        })
                });
            let subdoc_root_veil =
                (is_subdoc_html || is_subdoc_body) && parent_visibility != VisibilityMode::Hidden;
            let document_root = Some(node) == document_element || Some(node) == body;
            let ssr_content_veil = !has_unveiled_body_element
                && matches!(
                    dom.node_kind(node),
                    NodeKind::Element("div" | "main" | "article" | "section")
                )
                && content_context(dom, &parent_map, node);
            let visibility_mode = if in_source {
                VisibilityMode::Normal
            } else if ((document_root && document_visibility_is_hidden)
                || subdoc_root_veil
                || ssr_content_veil)
                && is_vis_hidden
            {
                VisibilityMode::RootVeil
            } else if disclosure_root
                && (is_vis_hidden || parent_visibility == VisibilityMode::Hidden)
            {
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
            let aria_hidden_clips = is_aria_hidden
                && (own_aria_hidden
                    || !visually_clipped_sole_link_label(
                        dom,
                        &parent_map,
                        styles,
                        &suppressed,
                        node,
                    ));
            let aria_and_visually_hidden = (values.visually_clipped
                && (aria_hidden_clips
                    || inside_cell
                    || parent.is_some_and(|p| {
                        visually_clipped_duplicates_parent_visible_text(
                            dom,
                            styles,
                            &suppressed,
                            p,
                            node,
                        )
                    })))
                || (values.opacity_zero && is_aria_hidden)
                || (own_aria_hidden
                    && parent.is_some_and(|p| {
                        aria_hidden_duplicates_parent_visible_text(
                            dom,
                            styles,
                            &suppressed,
                            p,
                            node,
                        )
                    }));
            if collapsed_table_part
                || ((values.display_none
                    || aria_and_visually_hidden
                    || (is_frame_host && visibility_mode == VisibilityMode::Hidden))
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

            let parent_item_block = {
                let mut anc = parent;
                let mut resolved = None;
                for _ in 0..32 {
                    let Some(p) = anc else {
                        break;
                    };
                    let Some(ps) = styles.get(&p).copied() else {
                        break;
                    };
                    if ps.display_contents {
                        anc = parent_map.get(&p).copied();
                        continue;
                    }
                    resolved = if ps.display_flex_col || ps.display_grid {
                        Some(true)
                    } else if ps.display_flex_row || ps.display_inline_grid {
                        Some(false)
                    } else {
                        None
                    };
                    break;
                }
                resolved
            };
            let out_of_flow =
                values.out_of_flow_positioned || (parent_item_block.is_none() && values.floated);
            let item_block = if values.out_of_flow_positioned {
                None
            } else {
                parent_item_block
            };
            if !inside_svg {
                if let Some(block) = item_block {
                    if block {
                        blocks.insert(node);
                    } else if has_style
                        && !out_of_flow
                        && !values.display_none
                        && !values.display_contents
                        && !values.display_inline
                        && !values.display_inline_block
                        && !values.display_inline_container
                        && !values.display_inline_list_item
                    {
                        // CSS Display 3 §2.2: a flex-row / inline-grid child whose own
                        // outer display is block-level (`block`, `flex`, `grid`,
                        // `table`, `list-item`) remains a distinct block box rather
                        // than collapsing onto the same line as an adjacent CTA/card.
                        blocks.insert(node);
                    } else {
                        inline_boundaries.insert(node);
                    }
                } else if has_style && !out_of_flow && !values.display_none {
                    if values.display_contents {
                        // CSS Display 3 §2.3: `display: contents` generates no box;
                        // margins do not apply.
                    } else if values.display_inline {
                        if (values.margin_inline_start
                            && !parent.is_some_and(|p| {
                                inline_margin_attaches_to_currency_prefix(
                                    dom,
                                    styles,
                                    &suppressed,
                                    p,
                                    node,
                                )
                            }))
                            || values.pseudo_before_separator
                        {
                            leading_boundaries.insert(node);
                        }
                        if values.margin_inline_end || values.pseudo_after_separator {
                            trailing_boundaries.insert(node);
                        }
                    } else if values.display_inline_list_item {
                        inline_boundaries.insert(node);
                    } else if values.display_inline_block || values.display_inline_container {
                        if matches!(
                            dom.node_kind(node),
                            NodeKind::Element("input" | "textarea" | "select" | "button")
                        ) || (values.inline_block_has_box_spacing
                            && !values.margin_inline_start
                            && !values.margin_inline_end)
                        {
                            inline_boundaries.insert(node);
                        } else {
                            if values.margin_inline_start || values.pseudo_before_separator {
                                leading_boundaries.insert(node);
                            }
                            if values.margin_inline_end || values.pseudo_after_separator {
                                trailing_boundaries.insert(node);
                            }
                        }
                    } else {
                        blocks.insert(node);
                    }
                }
                if values.visually_clipped
                    && !suppressed.contains(&node)
                    && !values.display_none
                    && matches!(dom.node_kind(node), NodeKind::Element(_))
                {
                    inline_boundaries.insert(node);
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

        let fragment_links = order.iter().any(|&node| {
            !suppressed.contains(&node)
                && !aria_hidden_nodes.contains(&node)
                && matches!(dom.node_kind(node), NodeKind::Element("a" | "area"))
                && dom.attribute(node, "href").is_some_and(|href| {
                    href.strip_prefix('#')
                        .is_some_and(|fragment| !fragment.is_empty())
                })
        });

        Self {
            dom,
            parent_map,
            suppressed,
            invisible,
            blocks,
            inline_boundaries,
            leading_boundaries,
            trailing_boundaries,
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
            && eligible_css_disclosure(dom, parent_map, target)
            && (matches!(
                dom.node_kind(target),
                NodeKind::Element("section" | "article" | "details")
            ) || dom.attribute(target, "role").is_some_and(|role| {
                ["tabpanel", "region"]
                    .iter()
                    .any(|value| has_role(role, value))
            }))
    })
}

fn details_is_popup_menu<D: Dom<NodeId = NodeId>>(dom: &D, details: NodeId) -> bool {
    if dom
        .attribute(details, "aria-haspopup")
        .is_some_and(has_popup)
    {
        return true;
    }
    dom.children(details).any(|child| {
        dom.node_kind(child) == NodeKind::Element("summary")
            && (dom.attribute(child, "aria-haspopup").is_some_and(has_popup)
                || dom.attribute(child, "role").is_some_and(|r| {
                    has_role(r, "button") && dom.attribute(child, "aria-expanded").is_none()
                }))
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
    if matches!(
        dom.node_kind(node),
        NodeKind::Element("script" | "style" | "template" | "noscript" | "svg")
    ) {
        return false;
    }
    let mut cur = node;
    loop {
        if dom
            .attribute(cur, "style")
            .is_some_and(has_inline_display_none)
            || dom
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
            || dom.attribute(cur, "role").is_some_and(|r| {
                has_role(r, "dialog") || has_role(r, "alertdialog") || has_role(r, "menu")
            })
        {
            return false;
        }
        let Some(&p) = parent_map.get(&cur) else {
            return true;
        };
        cur = p;
    }
}

/// Like [`eligible_css_disclosure`], but permits WAI-ARIA `role="menu"` on
/// navigation submenus while still rejecting explicit author suppression
/// (`[hidden]`, `[aria-hidden="true"]`, `[popover]`, `<dialog>`,
/// `aria-modal="true"`, inline `style="display:none"`, tables, templates).
fn eligible_nav_css_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    node: NodeId,
) -> bool {
    if matches!(
        dom.node_kind(node),
        NodeKind::Element("script" | "style" | "template" | "noscript" | "svg")
    ) {
        return false;
    }
    let mut cur = node;
    loop {
        if dom
            .attribute(cur, "style")
            .is_some_and(has_inline_display_none)
            || dom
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

fn in_nav_or_header_landmark<D: Dom<NodeId = NodeId>>(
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

/// Bounded scan confirming a collapsed container holds at least `min_links`
/// real navigation `<a href>` elements with non-empty text (excluding bare `#`
/// stubs) and does not embed a password/login form. When `reject_form` is true,
/// any embedded `<form>` also disqualifies the container and the scan runs to
/// completion so a trailing `<form>` cannot slip past early link matches.
fn has_semantic_nav_links<D: Dom<NodeId = NodeId>>(
    dom: &D,
    root: NodeId,
    min_links: usize,
) -> bool {
    has_semantic_nav_links_ex(dom, root, min_links, false)
}

fn has_semantic_nav_links_ex<D: Dom<NodeId = NodeId>>(
    dom: &D,
    root: NodeId,
    min_links: usize,
    reject_form: bool,
) -> bool {
    const MAX_STEPS: usize = 384;
    if reject_form && dom.node_kind(root) == NodeKind::Element("form") {
        return false;
    }
    let mut stack: Vec<NodeId> = dom.children(root).collect();
    stack.reverse();
    let mut steps = 0usize;
    let mut links = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > MAX_STEPS {
            break;
        }
        if let NodeKind::Element(tag) = dom.node_kind(cur) {
            if matches!(tag, "script" | "style" | "template" | "noscript" | "svg") {
                continue;
            }
            if dom
                .attribute(cur, "hidden")
                .is_some_and(|v| !v.trim().eq_ignore_ascii_case("until-found"))
                || dom
                    .attribute(cur, "aria-hidden")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            {
                continue;
            }
            if reject_form && tag == "form" {
                return false;
            }
            if tag == "input"
                && dom
                    .attribute(cur, "type")
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("password"))
            {
                return false;
            }
            if tag == "a"
                && dom.attribute(cur, "href").is_some_and(|h| {
                    let h = h.trim();
                    !h.is_empty() && h != "#" && !h.to_ascii_lowercase().starts_with("javascript:")
                })
                && element_has_non_empty_text(dom, cur)
            {
                links += 1;
                if !reject_form && links >= min_links {
                    return true;
                }
                continue;
            }
            let kids: Vec<NodeId> = dom.children(cur).collect();
            for kid in kids.into_iter().rev() {
                stack.push(kid);
            }
        }
    }
    links >= min_links
}

fn element_has_non_empty_text<D: Dom<NodeId = NodeId>>(dom: &D, root: NodeId) -> bool {
    let mut stack: Vec<NodeId> = dom.children(root).collect();
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > 32 {
            break;
        }
        match dom.node_kind(cur) {
            NodeKind::Text(t) if !t.trim().is_empty() => return true,
            NodeKind::Element(tag)
                if !matches!(tag, "script" | "style" | "template" | "noscript" | "svg") =>
            {
                for kid in dom.children(cur) {
                    stack.push(kid);
                }
            }
            _ => {}
        }
    }
    false
}

/// Pure HTML CSS-checkbox-hack disclosure: container `node` has a sibling
/// `<input type="checkbox">` (paired with a `<label for="{id}">` or
/// `role="button"`) and contains semantic navigation links.
fn is_checkbox_toggled_nav_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    node: NodeId,
) -> bool {
    if !matches!(
        dom.node_kind(node),
        NodeKind::Element("div" | "nav" | "ul" | "ol" | "menu" | "aside")
    ) {
        return false;
    }
    let Some(&parent) = parent_map.get(&node) else {
        return false;
    };
    let siblings: Vec<NodeId> = dom.children(parent).collect();
    let mut checkbox_ids: Vec<&str> = Vec::new();
    let mut has_button_checkbox = false;
    for &sib in &siblings {
        if sib == node || dom.node_kind(sib) != NodeKind::Element("input") {
            continue;
        }
        if !dom
            .attribute(sib, "type")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("checkbox"))
        {
            continue;
        }
        if dom.attribute(sib, "hidden").is_some()
            || dom
                .attribute(sib, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        {
            continue;
        }
        if dom
            .attribute(sib, "role")
            .is_some_and(|r| has_role(r, "button"))
        {
            has_button_checkbox = true;
        }
        if let Some(id) = dom.attribute(sib, "id").filter(|id| !id.is_empty()) {
            checkbox_ids.push(id);
        }
    }
    let has_paired_label = !checkbox_ids.is_empty()
        && siblings.iter().any(|&sib| {
            dom.node_kind(sib) == NodeKind::Element("label")
                && dom
                    .attribute(sib, "for")
                    .is_some_and(|f| checkbox_ids.contains(&f))
        });
    (has_paired_label || has_button_checkbox) && has_semantic_nav_links(dom, node, 2)
}

/// Navigation-landmark nested submenu list: `<ul>`/`<ol>`/`<menu>` nested
/// inside an `<li>` (directly or via a single `<div>` wrapper) within a
/// `<nav>`, `<header>`, or `role="navigation"|"banner"|"menubar"` landmark.
fn is_nav_landmark_submenu_list<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    node: NodeId,
) -> bool {
    if !matches!(dom.node_kind(node), NodeKind::Element("ul" | "ol" | "menu")) {
        return false;
    }
    let Some(&parent) = parent_map.get(&node) else {
        return false;
    };
    let inside_li = match dom.node_kind(parent) {
        NodeKind::Element("li") => true,
        NodeKind::Element("div") => parent_map
            .get(&parent)
            .is_some_and(|&gp| dom.node_kind(gp) == NodeKind::Element("li")),
        _ => false,
    };
    inside_li
        && in_nav_or_header_landmark(dom, parent_map, parent)
        && has_semantic_nav_links(dom, node, 1)
}

fn has_hidden_ancestor(
    parent_map: &HashMap<NodeId, NodeId>,
    styles: &HashMap<NodeId, MarkdownStyle>,
    mut node: NodeId,
) -> bool {
    while let Some(&parent) = parent_map.get(&node) {
        if styles.get(&parent).is_some_and(|s| {
            s.display_none || s.hides_contents || s.visibility_hidden || s.visibility_collapse
        }) {
            return true;
        }
        node = parent;
    }
    false
}

/// Pure-CSS `:hover` / `:focus-within` navigation disclosure: `node` itself is
/// CSS-hidden, has an active stylesheet rule revealing it on an ancestor or
/// preceding-sibling `:hover` / `:focus-within`, sits under visible ancestors
/// (so a pointer/focus trigger can actually reach it on the rendered desktop
/// page without piercing hidden mobile drawers or modals), and contains at
/// least two real navigation links with no embedded `<form>` or password input.
fn is_hover_revealed_nav_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    styles: &HashMap<NodeId, MarkdownStyle>,
    node: NodeId,
) -> bool {
    if !matches!(
        dom.node_kind(node),
        NodeKind::Element("div" | "nav" | "ul" | "ol" | "menu" | "aside" | "section" | "dl")
    ) {
        return false;
    }
    let Some(st) = styles.get(&node) else {
        return false;
    };
    if !st.hover_revealed || !(st.display_none || st.visibility_hidden || st.visibility_collapse) {
        return false;
    }
    if has_hidden_ancestor(parent_map, styles, node) {
        return false;
    }
    has_semantic_nav_links_ex(dom, node, 2, true)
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

/// True when `node` starts with an ASCII digit and its immediately preceding
/// visible inline content inside `parent` is a standalone currency/sign prefix
/// (e.g. `<small>$</small><b style="margin-left:5px">10</b><span>.90</span>`),
/// keeping compound numeric scalars contiguous while preserving word boundaries
/// on general spaced inline runs (`<span>or 9 x</span><b style="margin-left:5px">$1.21</b>`).
fn inline_margin_attaches_to_currency_prefix<D: Dom<NodeId = NodeId>>(
    dom: &D,
    styles: &HashMap<NodeId, MarkdownStyle>,
    suppressed: &HashSet<NodeId>,
    parent: NodeId,
    node: NodeId,
) -> bool {
    let Some(self_text) =
        collect_normalized_visible_text(dom, styles, suppressed, node, None, true)
    else {
        return false;
    };
    if !self_text.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    let mut prev_vis: Option<String> = None;
    for sib in dom.children(parent) {
        if sib == node {
            break;
        }
        if suppressed.contains(&sib) {
            continue;
        }
        let s = match dom.node_kind(sib) {
            NodeKind::Text(t) => Some(t.trim().to_string()),
            NodeKind::Element(_) => {
                collect_normalized_visible_text(dom, styles, suppressed, sib, None, true)
            }
            _ => None,
        };
        if let Some(txt) = s.filter(|t| !t.is_empty()) {
            prev_vis = Some(txt);
        }
    }
    prev_vis.is_some_and(|p| {
        matches!(
            p.trim(),
            "$" | "£" | "€" | "¥" | "₹" | "₩" | "₽" | "+" | "-" | "−"
        )
    })
}

/// True when `clipped_node` (already proven to be 0/1px visually clipped via CSS
/// box rules) repeats verbatim the non-clipped visible text already present in
/// `parent` — e.g. `<a href="...">Explore products<span class="visually-hidden"> Explore products</span></a>`.
/// Preserves `.sr-only` labels on icon-only controls (`<a><svg/><span class="sr-only">Search</span></a>`)
/// and disambiguating suffixes (`<a>Read more<span class="sr-only"> about Rust</span></a>`).
fn visually_clipped_duplicates_parent_visible_text<D: Dom<NodeId = NodeId>>(
    dom: &D,
    styles: &HashMap<NodeId, MarkdownStyle>,
    suppressed: &HashSet<NodeId>,
    parent: NodeId,
    clipped_node: NodeId,
) -> bool {
    let Some(clipped_text) =
        collect_normalized_visible_text(dom, styles, suppressed, clipped_node, None, false)
    else {
        return false;
    };
    if clipped_text.is_empty() {
        return false;
    }
    let Some(visible_text) =
        collect_normalized_visible_text(dom, styles, suppressed, parent, Some(clipped_node), true)
    else {
        return false;
    };
    !visible_text.is_empty() && visible_text.eq_ignore_ascii_case(&clipped_text)
}

/// True when `clipped_node` (which does NOT carry `aria-hidden="true"` on
/// itself) is the sole accessible text label inside a non-suppressed,
/// non-`aria-hidden` `<a href>` (e.g. a stretched card link inside an inactive
/// carousel slide `<div class="slick-slide" aria-hidden="true"><a href="..."><span class="sr-only">Title</span></a></div>`).
/// Suppressing such a span leaves a broken empty `[](url)` in Markdown.
fn visually_clipped_sole_link_label<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    styles: &HashMap<NodeId, MarkdownStyle>,
    suppressed: &HashSet<NodeId>,
    clipped_node: NodeId,
) -> bool {
    let mut cur = parent_map.get(&clipped_node).copied();
    let mut anchor = None;
    for _ in 0..6 {
        let Some(p) = cur else {
            break;
        };
        if suppressed.contains(&p)
            || dom
                .attribute(p, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        {
            return false;
        }
        if dom.node_kind(p) == NodeKind::Element("a") {
            let valid_href = dom.attribute(p, "href").is_some_and(|h| {
                let h = h.trim();
                !h.is_empty()
                    && !h.starts_with('#')
                    && !h.to_ascii_lowercase().starts_with("javascript:")
            });
            if valid_href {
                anchor = Some(p);
            }
            break;
        }
        cur = parent_map.get(&p).copied();
    }
    let Some(anchor) = anchor else {
        return false;
    };
    collect_normalized_visible_text(dom, styles, suppressed, anchor, Some(clipped_node), true)
        .is_some_and(|t| t.is_empty())
}

/// True when an explicitly `aria-hidden="true"` visual copy (`<span>225M+</span><span aria-hidden="true">225M+</span>`)
/// repeats verbatim the non-`aria-hidden` visible text already present in its
/// parent, while containing no links or table structure of its own.
fn aria_hidden_duplicates_parent_visible_text<D: Dom<NodeId = NodeId>>(
    dom: &D,
    styles: &HashMap<NodeId, MarkdownStyle>,
    suppressed: &HashSet<NodeId>,
    parent: NodeId,
    ah_node: NodeId,
) -> bool {
    if matches!(
        dom.node_kind(ah_node),
        NodeKind::Element("table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "a")
    ) {
        return false;
    }
    const MAX_STEPS: usize = 64;
    const MAX_BYTES: usize = 256;
    let mut stack: Vec<NodeId> = dom.children(ah_node).collect();
    stack.reverse();
    let mut ah_text = String::new();
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > MAX_STEPS {
            return false;
        }
        if suppressed.contains(&cur) {
            continue;
        }
        match dom.node_kind(cur) {
            NodeKind::Text(t) => {
                for word in t.split_whitespace() {
                    if !ah_text.is_empty() {
                        ah_text.push(' ');
                    }
                    ah_text.push_str(word);
                    if ah_text.len() > MAX_BYTES {
                        return false;
                    }
                }
            }
            NodeKind::Element(tag) => {
                if matches!(tag, "script" | "style" | "template" | "noscript" | "svg") {
                    continue;
                }
                if tag == "a" && dom.attribute(cur, "href").is_some() {
                    return false;
                }
                if let Some(st) = styles.get(&cur) {
                    if st.display_none
                        || st.hides_contents
                        || st.visibility_hidden
                        || st.visibility_collapse
                    {
                        continue;
                    }
                }
                let kids: Vec<NodeId> = dom.children(cur).collect();
                for kid in kids.into_iter().rev() {
                    stack.push(kid);
                }
            }
            _ => {}
        }
    }
    if ah_text.is_empty() {
        return false;
    }
    let Some(visible_text) =
        collect_normalized_visible_text(dom, styles, suppressed, parent, Some(ah_node), true)
    else {
        return false;
    };
    !visible_text.is_empty() && visible_text.eq_ignore_ascii_case(&ah_text)
}

fn collect_normalized_visible_text<D: Dom<NodeId = NodeId>>(
    dom: &D,
    styles: &HashMap<NodeId, MarkdownStyle>,
    suppressed: &HashSet<NodeId>,
    root: NodeId,
    skip_node: Option<NodeId>,
    skip_visually_clipped: bool,
) -> Option<String> {
    const MAX_STEPS: usize = 64;
    const MAX_BYTES: usize = 256;
    let mut stack: Vec<NodeId> = dom.children(root).collect();
    stack.reverse();
    let mut out = String::new();
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > MAX_STEPS {
            return None;
        }
        if Some(cur) == skip_node || suppressed.contains(&cur) {
            continue;
        }
        match dom.node_kind(cur) {
            NodeKind::Text(t) => {
                for word in t.split_whitespace() {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(word);
                    if out.len() > MAX_BYTES {
                        return None;
                    }
                }
            }
            NodeKind::Element(tag) => {
                if matches!(tag, "script" | "style" | "template" | "noscript" | "svg") {
                    continue;
                }
                if dom
                    .attribute(cur, "hidden")
                    .is_some_and(|v| !v.trim().eq_ignore_ascii_case("until-found"))
                    || dom
                        .attribute(cur, "aria-hidden")
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
                {
                    continue;
                }
                if let Some(st) = styles.get(&cur) {
                    if st.display_none
                        || st.hides_contents
                        || st.visibility_hidden
                        || st.visibility_collapse
                        || (skip_visually_clipped && st.visually_clipped)
                    {
                        continue;
                    }
                }
                let kids: Vec<NodeId> = dom.children(cur).collect();
                for kid in kids.into_iter().rev() {
                    stack.push(kid);
                }
            }
            _ => {}
        }
    }
    Some(out)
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
                        | "colgroup"
                        | "col"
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

    fn has_leading_text_boundary(&self, node: Self::NodeId) -> bool {
        self.inline_boundaries.contains(&node) || self.leading_boundaries.contains(&node)
    }

    fn has_trailing_text_boundary(&self, node: Self::NodeId) -> bool {
        self.inline_boundaries.contains(&node) || self.trailing_boundaries.contains(&node)
    }

    fn may_have_fragment_links(&self) -> bool {
        self.fragment_links
    }
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    #[tokio::test]
    async fn round33_carousel_sr_only_links_svg_icons_pseudo_sep_and_aria_hidden_dup() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .vh { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); }\
            .sep::before { content: ''; display: inline-block; width: 4px; height: 4px; margin: 0 4px; }\
            .dot::before { content: ''; display: inline-block; width: 3px; margin: 0 3px; }\
            svg { display: inline-block; }\
            path { display: block; }\
            </style></head><body>\
            <div class='slide' aria-hidden='true'>\
                <a href='https://shop.test/p/1' aria-label='Green Tea'><span class='vh'>Green Tea</span></a>\
                <a href='https://shop.test/p/2' aria-label='Red Tea'><span class='vh' aria-hidden='true'>SelfHidden</span></a>\
            </div>\
            <a href='https://tickets.test/ev/1'><span>Find Tickets</span><svg aria-hidden='true'><path d='M0 0L1 1'/></svg><span class='vh'>Concert Night</span></a>\
            <div>Arena Name<span class='sep'></span>Detroit, MI</div>\
            <div><span>Tue</span><span class='dot'><span>Dec 08</span></span><span class='dot'><span>7:30 PM</span></span></div>\
            <div><span><span>225M+</span><span aria-hidden='true'>225M+</span></span> developers</div>\
            </body></html>";
        page.navigate(&format!("data:text/html,{html}"))
            .await
            .expect("navigate");
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("[Green Tea](https://shop.test/p/1)"),
            "carousel slide sole .vh link label must be preserved: {md}"
        );
        assert!(
            md.contains("[Red Tea](https://shop.test/p/2)") && !md.contains("SelfHidden"),
            "self aria-hidden .vh span stays suppressed while non-aria-hidden <a> falls back to aria-label: {md}"
        );
        assert!(
            md.contains("[Find Tickets Concert Night](https://tickets.test/ev/1)"),
            "inline <a> with <svg><path> and .vh span must stay single-line without <br> and with space: {md}"
        );
        assert!(
            md.contains("Arena Name Detroit, MI"),
            "inline ::before separator box must prevent word fusion: {md}"
        );
        assert!(
            md.contains("Tue Dec 08 7:30 PM"),
            "chained ::before dot separators must separate inline date tokens: {md}"
        );
        assert_eq!(
            md.matches("225M+").count(),
            1,
            "duplicate aria-hidden sibling repeating visible text must be deduplicated: {md}"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn inline_flex_badge_box_spacing_separates_adjacent_links() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .badge { display: inline-flex; align-items: center; justify-content: center; min-width: 16px; }\
            .pill { display: inline-flex; padding: 0 4px; }\
            </style></head><body>\
            <div><span class='badge' aria-label='Explicit'>E</span><a href='https://music.test/artist/1'>Drake</a></div>\
            <div><span class='pill'>NEW</span><a href='https://music.test/album/1'>Release</a></div>\
            </body></html>";
        page.navigate(&format!("data:text/html,{html}"))
            .await
            .expect("navigate");
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("E [Drake](https://music.test/artist/1)"),
            "inline-flex badge with min-width must separate from adjacent link: {md}"
        );
        assert!(
            md.contains("NEW [Release](https://music.test/album/1)"),
            "inline-flex pill with horizontal padding must separate from adjacent link: {md}"
        );
    }
}
