//! Mock-layout box width classification and CSS Flexbox intrinsic main-size
//! estimation for `LayoutPolicy::Mock`.
//!
//! When full Taffy box layout is skipped (`LayoutPolicy::Mock`, used on
//! headless `/fetch`), scripts still query `getBoundingClientRect()` /
//! `offsetWidth` for responsive navigation overflow and tab-bar measurements.
//! This module classifies auto-width elements from the cached CSS cascade and
//! live inline styles:
//! - explicit pixel `width` -> exact px
//! - CSS 2.1 shrink-to-fit (`inline-*`, floats, OOF auto-width, `table-cell`,
//!   leaf horizontal flex items) -> `"shrink"`
//! - CSS Flexbox §9.2 inflexible (`flex: none` / `flex-shrink: 0`) or sibling
//!   multi-child horizontal flex clusters (e.g. split left/right header bars)
//!   -> sum of visible in-flow children's intrinsic widths (transparently
//!   flattening `display: contents` per CSS Display Level 3 §2.1, skipping
//!   `display: none` and out-of-flow descendants, and honoring live inline
//!   `style="display: ..."` writes even while `style_cache` is burst-borrowed)
//! - block containers -> `"block"`

use std::collections::HashMap;

use diting_dom::{DomTree, NodeData, NodeId};

use super::dom_style::style_property_map;
use super::layout_run::ensure_layout_run;
use super::JsState;

/// Extract the effective inline `style="display: ..."` value (lowercased,
/// stripped of `!important`) for `nid`, if an explicit `display` declaration is
/// present on its live `style` attribute.
pub(super) fn inline_display_override(dom: &DomTree, nid: NodeId) -> Option<String> {
    let raw = dom
        .with_node(nid, |n| n.get_attribute("style").map(str::to_string))
        .flatten()?;
    if !raw
        .as_bytes()
        .windows(7)
        .any(|w| w.eq_ignore_ascii_case(b"display"))
    {
        return None;
    }
    let mut chosen: Option<(String, bool)> = None;
    for decl in diting_runtime::webidl::css_rules_parse_d1m::split_css_decls(&raw) {
        let Some((lhs, rhs)) = decl.split_once(':') else {
            continue;
        };
        if !lhs.trim().eq_ignore_ascii_case("display") {
            continue;
        }
        let lower = rhs.trim().to_ascii_lowercase();
        let imp = lower.ends_with("!important");
        let clean = lower.trim_end_matches("!important").trim();
        if clean.is_empty() {
            continue;
        }
        if !chosen
            .as_ref()
            .is_some_and(|(_, prev_imp)| *prev_imp && !imp)
        {
            chosen = Some((clean.to_string(), imp));
        }
    }
    chosen.map(|(val, _)| val)
}

fn inline_px_prop(dom: &DomTree, nid: NodeId, prop: &str) -> Option<f64> {
    let raw = dom
        .with_node(nid, |n| n.get_attribute("style").map(str::to_string))
        .flatten()?;
    if !raw
        .as_bytes()
        .windows(prop.len())
        .any(|w| w.eq_ignore_ascii_case(prop.as_bytes()))
    {
        return None;
    }
    let map = style_property_map(&raw);
    let val = map.get(prop)?;
    let clean = val
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches("!important")
        .trim()
        .to_string();
    let num = clean.strip_suffix("px")?.trim().parse::<f64>().ok()?;
    num.is_finite().then_some(num)
}

fn inline_px_width(dom: &DomTree, nid: NodeId) -> Option<f64> {
    inline_px_prop(dom, nid, "width").filter(|&n| n >= 0.0)
}

fn inline_position_override(dom: &DomTree, nid: NodeId) -> Option<String> {
    let raw = dom
        .with_node(nid, |n| n.get_attribute("style").map(str::to_string))
        .flatten()?;
    if !raw
        .as_bytes()
        .windows(8)
        .any(|w| w.eq_ignore_ascii_case(b"position"))
    {
        return None;
    }
    let map = style_property_map(&raw);
    let val = map.get("position")?;
    let clean = val
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches("!important")
        .trim()
        .to_string();
    (!clean.is_empty()).then_some(clean)
}

fn is_inert_tag(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element().is_none_or(|e| {
            matches!(
                e.local.as_str(),
                "script" | "style" | "template" | "noscript"
            )
        })
    })
    .unwrap_or(true)
}

fn is_effectively_display_none(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> bool {
    if live_inline {
        if let Some(d) = inline_display_override(dom, nid) {
            return d == "none";
        }
    }
    match styles.get(&nid) {
        Some(s) => s.display == Some(diting_css::Display::None),
        None => inline_display_override(dom, nid).as_deref() == Some("none"),
    }
}

fn is_effectively_display_contents(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> bool {
    if live_inline {
        if let Some(d) = inline_display_override(dom, nid) {
            return d == "contents";
        }
    }
    match styles.get(&nid) {
        Some(s) => s.display_contents,
        None => inline_display_override(dom, nid).as_deref() == Some("contents"),
    }
}

fn is_out_of_flow(styles: &HashMap<NodeId, diting_css::ComputedStyle>, nid: NodeId) -> bool {
    styles.get(&nid).is_some_and(|s| {
        matches!(
            s.position,
            Some(diting_css::PositionMode::Absolute | diting_css::PositionMode::Fixed)
        )
    })
}

fn is_mock_landmark_tag(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element().is_some_and(|e| {
            matches!(
                e.local.as_str(),
                "main"
                    | "article"
                    | "section"
                    | "header"
                    | "footer"
                    | "nav"
                    | "aside"
                    | "form"
                    | "table"
            )
        })
    })
    .unwrap_or(false)
}

fn layout_parent_skipping_contents(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    mut cur: NodeId,
    live_inline: bool,
) -> Option<NodeId> {
    for _ in 0..8 {
        let p = dom.with_node(cur, |n| n.parent).flatten()?;
        if !dom.with_node(p, |n| n.is_element()).unwrap_or(false) {
            return None;
        }
        if is_effectively_display_contents(dom, styles, p, live_inline) {
            cur = p;
            continue;
        }
        return Some(p);
    }
    None
}

fn count_non_inert_element_children(dom: &DomTree, parent: NodeId) -> usize {
    dom.children(parent)
        .into_iter()
        .filter(|&c| !is_inert_tag(dom, c))
        .count()
}

fn is_horizontal_flex_container(
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
) -> bool {
    use diting_css::{Display, FlexDirection};
    styles.get(&nid).is_some_and(|s| {
        s.display == Some(Display::Flex)
            && !matches!(
                s.flex_direction,
                Some(FlexDirection::Column | FlexDirection::ColumnReverse)
            )
    })
}

/// Count visible in-flow element children of `parent`, transparently flattening
/// `display: contents` wrappers (CSS Display Level 3 §2.1) and skipping
/// `display: none`, inert, and out-of-flow elements.
fn count_visible_flow_children(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    parent: NodeId,
    live_inline: bool,
    depth: u8,
) -> usize {
    if depth > 4 {
        return 0;
    }
    let mut count = 0usize;
    for child in dom.children(parent) {
        if is_inert_tag(dom, child)
            || is_effectively_display_none(dom, styles, child, live_inline)
            || is_out_of_flow(styles, child)
        {
            continue;
        }
        if is_effectively_display_contents(dom, styles, child, live_inline) {
            count += count_visible_flow_children(dom, styles, child, live_inline, depth + 1);
        } else {
            count += 1;
        }
    }
    count
}

fn collect_visible_flow_children(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    parent: NodeId,
    live_inline: bool,
    depth: u8,
    out: &mut Vec<NodeId>,
) {
    if depth > 4 || out.len() >= 64 {
        return;
    }
    for child in dom.children(parent) {
        if out.len() >= 64 {
            break;
        }
        if is_inert_tag(dom, child)
            || is_effectively_display_none(dom, styles, child, live_inline)
            || is_out_of_flow(styles, child)
        {
            continue;
        }
        if is_effectively_display_contents(dom, styles, child, live_inline) {
            collect_visible_flow_children(dom, styles, child, live_inline, depth + 1, out);
        } else {
            out.push(child);
        }
    }
}

/// Whether `nid` (a non-landmark, auto-width, non-growing horizontal flex
/// container that is itself a flex item of a horizontal flex parent) should
/// report its intrinsic content width (sum of visible flow children) instead of
/// expanding to the full viewport width.
///
/// Matches CSS Flexbox Level 1 §9.2 in two general cases:
/// 1. Explicit `flex: none` / `flex-shrink: 0` (declared inflexible/content-sized).
/// 2. Sibling multi-child horizontal flex clusters in the same horizontal flex
///    row (e.g. left nav cluster + right action cluster inside a split header):
///    two side-by-side clusters cannot both span 100% of the parent width.
fn should_size_flex_row_by_content(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    style: &diting_css::ComputedStyle,
    live_inline: bool,
) -> bool {
    use diting_css::Length;
    if is_mock_landmark_tag(dom, nid) || !is_horizontal_flex_container(styles, nid) {
        return false;
    }
    let width_is_auto = matches!(style.width, None | Some(Length::Auto));
    let basis_is_auto = matches!(style.flex_basis, None | Some(Length::Auto));
    let grows = style.flex_grow.is_some_and(|g| g > 0.0);
    if !width_is_auto || !basis_is_auto || grows {
        return false;
    }
    let Some(parent) = layout_parent_skipping_contents(dom, styles, nid, live_inline) else {
        return false;
    };
    if !is_horizontal_flex_container(styles, parent) {
        return false;
    }
    // CSS Flexbox Level 1 §9.2 & §8.1: inflexible (`flex-shrink: 0`) items and
    // auto-margin flex items (`margin-left/right: auto`) must size to their
    // intrinsic content width rather than expanding to 100% of the flex line.
    if style.flex_shrink == Some(0.0)
        || matches!(style.margin.left, Some(Length::Auto))
        || matches!(style.margin.right, Some(Length::Auto))
    {
        return true;
    }
    // Single-child horizontal flex items already shrink via
    // `is_horizontal_flex_bar_item`; only multi-child sibling clusters need
    // content-sum sizing so two side-by-side clusters don't both expand to 100%.
    if count_visible_flow_children(dom, styles, nid, live_inline, 0) < 2 {
        return false;
    }
    let mut siblings = Vec::new();
    collect_visible_flow_children(dom, styles, parent, live_inline, 0, &mut siblings);
    siblings.into_iter().any(|sib| {
        sib != nid
            && is_horizontal_flex_container(styles, sib)
            && count_visible_flow_children(dom, styles, sib, live_inline, 0) >= 2
    })
}

/// Estimate the intrinsic horizontal width of a single visible flex item leaf
/// (e.g. nav link, icon button, logo) while ignoring hidden (`display: none`)
/// and out-of-flow (`position: absolute|fixed`) subtrees such as dropdown menus.
fn estimate_flex_leaf_width(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    root: NodeId,
    live_inline: bool,
) -> f64 {
    let mut text_chars = 0usize;
    let mut in_ws = true;
    let mut icon_px: Option<f64> = None;
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        if visited >= 64 {
            break;
        }
        visited += 1;
        if cur != root {
            let is_el = dom.with_node(cur, |n| n.is_element()).unwrap_or(false);
            if is_el
                && (is_inert_tag(dom, cur)
                    || is_effectively_display_none(dom, styles, cur, live_inline)
                    || is_out_of_flow(styles, cur))
            {
                continue;
            }
        }
        let step = dom.with_node(cur, |n| match &n.data {
            NodeData::Text { contents } => Some((Some(contents.to_string()), None)),
            NodeData::Element { name, .. } => {
                let icon_w = if matches!(name.local.as_str(), "svg" | "img") {
                    n.get_attribute("width")
                        .and_then(|w| w.trim().trim_end_matches("px").parse::<f64>().ok())
                        .filter(|w| *w > 0.0 && w.is_finite())
                } else {
                    None
                };
                Some((None, icon_w))
            }
            _ => None,
        });
        if let Some(Some((text_opt, icon_opt))) = step {
            if let Some(t) = text_opt {
                for ch in t.chars() {
                    if ch.is_whitespace() {
                        if !in_ws && text_chars < 32 {
                            text_chars += 1;
                            in_ws = true;
                        }
                    } else {
                        in_ws = false;
                        if text_chars < 32 {
                            text_chars += 1;
                        }
                    }
                }
            }
            if icon_px.is_none() {
                icon_px = icon_opt;
            }
        }
        let children = dom.children(cur);
        for c in children.into_iter().rev() {
            stack.push(c);
        }
    }
    if in_ws && text_chars > 0 {
        text_chars = text_chars.saturating_sub(1);
    }
    if text_chars > 0 {
        (text_chars as f64 * 7.5 + 16.0).clamp(36.0, 120.0)
    } else if let Some(w) = icon_px {
        w.clamp(16.0, 80.0) + 12.0
    } else {
        40.0
    }
}

/// Sum the intrinsic main-axis widths of visible flow children of a horizontal
/// flex container, flattening `display: contents` wrappers and ignoring hidden
/// (`display: none`) and out-of-flow descendants.
fn intrinsic_horizontal_flex_width(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
    depth: u8,
) -> f64 {
    use diting_css::Length;
    if depth > 4 {
        return 0.0;
    }
    let mut total = 0.0f64;
    for child in dom.children(nid) {
        if is_inert_tag(dom, child)
            || is_effectively_display_none(dom, styles, child, live_inline)
            || is_out_of_flow(styles, child)
        {
            continue;
        }
        if is_effectively_display_contents(dom, styles, child, live_inline) {
            total += intrinsic_horizontal_flex_width(dom, styles, child, live_inline, depth + 1);
            continue;
        }
        let explicit = if live_inline {
            inline_px_width(dom, child).or_else(|| {
                styles.get(&child).and_then(|s| match s.width {
                    Some(Length::Px(px)) if px >= 0.0 && px.is_finite() => Some(px as f64),
                    _ => None,
                })
            })
        } else {
            styles.get(&child).and_then(|s| match s.width {
                Some(Length::Px(px)) if px >= 0.0 && px.is_finite() => Some(px as f64),
                _ => None,
            })
        };
        if let Some(px) = explicit {
            total += px;
        } else if depth < 4 && is_horizontal_sub_bar(dom, styles, child, live_inline) {
            total += intrinsic_horizontal_flex_width(dom, styles, child, live_inline, depth + 1);
        } else {
            total += estimate_flex_leaf_width(dom, styles, child, live_inline);
        }
    }
    total.round()
}

fn is_horizontal_sub_bar(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> bool {
    if is_horizontal_flex_container(styles, nid) {
        return true;
    }
    if styles.get(&nid).is_some_and(|s| {
        (s.display == Some(diting_css::Display::InlineBlock) || s.display_inline_flex)
            && is_multi_item_inline_bar(dom, styles, nid, live_inline, s.display_inline_flex)
    }) {
        return true;
    }
    let mut children = Vec::new();
    collect_visible_flow_children(dom, styles, nid, live_inline, 0, &mut children);
    if children.len() == 1 {
        let only = children[0];
        return is_horizontal_flex_container(styles, only)
            || styles.get(&only).is_some_and(|s| {
                (s.display == Some(diting_css::Display::InlineBlock) || s.display_inline_flex)
                    && is_multi_item_inline_bar(
                        dom,
                        styles,
                        only,
                        live_inline,
                        s.display_inline_flex,
                    )
            });
    }
    false
}

fn is_horizontal_flex_bar_item(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> bool {
    use diting_css::JustifyMode;
    if is_mock_landmark_tag(dom, nid) {
        return false;
    }
    // A nested horizontal flex container with multiple children (e.g. a tab
    // strip inside a header bar) is itself a multi-item sub-bar, not a single
    // leaf item; shrinking it to 100px makes overflow scripts think 0 items fit.
    if is_horizontal_flex_container(styles, nid) && count_non_inert_element_children(dom, nid) >= 2
    {
        return false;
    }
    let mut cur = nid;
    for depth in 0..4 {
        if styles
            .get(&cur)
            .and_then(|s| s.flex_grow)
            .is_some_and(|g| g > 0.0)
        {
            return false;
        }
        let Some(p) = layout_parent_skipping_contents(dom, styles, cur, live_inline) else {
            return false;
        };
        if is_horizontal_flex_container(styles, p) {
            let n_children = count_non_inert_element_children(dom, p);
            // CSS Flexbox Level 1 §8.1 & §8.2: free space between two flex
            // items is distributed either by `justify-content: space-*` or by
            // an `auto` inline margin (`margin-left/right: auto`) on a flex item.
            let distributed = styles.get(&p).is_some_and(|ps| {
                matches!(
                    ps.justify_content,
                    Some(
                        JustifyMode::SpaceBetween
                            | JustifyMode::SpaceAround
                            | JustifyMode::SpaceEvenly
                    )
                )
            }) || dom.children(p).into_iter().any(|sib| {
                !is_inert_tag(dom, sib)
                    && styles.get(&sib).is_some_and(|ss| {
                        matches!(ss.margin.left, Some(diting_css::Length::Auto))
                            || matches!(ss.margin.right, Some(diting_css::Length::Auto))
                    })
            });
            if n_children >= 3 || (n_children == 2 && distributed) {
                return true;
            }
        }
        let p_width_auto = styles
            .get(&p)
            .is_none_or(|ps| matches!(ps.width, None | Some(diting_css::Length::Auto)));
        if depth < 3
            && p_width_auto
            && !is_mock_landmark_tag(dom, p)
            && count_non_inert_element_children(dom, p) == 1
        {
            cur = p;
            continue;
        }
        break;
    }
    false
}

fn is_mock_nav_tag(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element().is_some_and(|e| e.local.as_str() == "nav")
    })
    .unwrap_or(false)
}

fn classify_mock_box_width_inline(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> String {
    if let Some(raw) = dom
        .with_node(nid, |n| n.get_attribute("style").map(str::to_string))
        .flatten()
    {
        let map = style_property_map(&raw);
        let clean = |k: &str| {
            map.get(k).map(|v| {
                v.trim()
                    .to_ascii_lowercase()
                    .trim_end_matches("!important")
                    .trim()
                    .to_string()
            })
        };
        let float_suffix = match clean("float").as_deref() {
            Some("left") => ":fl",
            Some("right") => ":fr",
            _ => "",
        };
        if let Some(d) = clean("display") {
            if d.starts_with("inline") || d == "contents" || d == "none" {
                return format!("shrink{float_suffix}");
            }
        }
        let is_oof = matches!(clean("position").as_deref(), Some("absolute" | "fixed"));
        let width_auto = matches!(clean("width").as_deref(), None | Some("" | "auto"));
        let left_auto = matches!(clean("left").as_deref(), None | Some("" | "auto"));
        let right_auto = matches!(clean("right").as_deref(), None | Some("" | "auto"));
        let is_float = !float_suffix.is_empty();
        let is_table_cell = clean("display").as_deref() == Some("table-cell");
        if width_auto
            && ((is_oof && (left_auto || right_auto)) || is_float || is_table_cell)
            && (!is_mock_landmark_tag(dom, nid) || (is_float && is_mock_nav_tag(dom, nid)))
        {
            return format!("shrink{float_suffix}");
        }
        if is_float {
            return format!("block{float_suffix}");
        }
    }
    if is_horizontal_flex_bar_item(dom, styles, nid, live_inline) {
        return "shrink".into();
    }
    "null".into()
}

fn is_inline_level_child(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> bool {
    use diting_css::{Display, FloatSide};
    if live_inline {
        if let Some(d) = inline_display_override(dom, nid) {
            return d.starts_with("inline");
        }
    }
    if let Some(s) = styles.get(&nid) {
        return matches!(s.display, Some(Display::Inline | Display::InlineBlock))
            || s.display_inline_flex
            || s.display_inline_grid
            || s.display_inline_table
            || s.display_inline_list_item
            || matches!(s.float_side, Some(FloatSide::Left | FloatSide::Right));
    }
    dom.with_node(nid, |n| {
        n.as_element().is_some_and(|e| {
            matches!(
                e.local.as_str(),
                "a" | "span" | "button" | "img" | "svg" | "label" | "strong" | "em" | "b" | "i"
            )
        })
    })
    .unwrap_or(false)
}

/// Whether `nid` (`display: inline-block` or `inline-flex`) lays out multiple
/// visible horizontal children side-by-side (e.g. a horizontal `<ul class="scopes">`
/// nav bar whose `<li>` items are `inline-block` or floated), so its intrinsic
/// width is the sum of those children rather than a single 100px leaf cell.
fn is_multi_item_inline_bar(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
    is_inline_flex: bool,
) -> bool {
    let mut children = Vec::new();
    collect_visible_flow_children(dom, styles, nid, live_inline, 0, &mut children);
    if children.len() < 2 {
        return false;
    }
    if is_inline_flex {
        return !matches!(
            styles.get(&nid).and_then(|s| s.flex_direction),
            Some(diting_css::FlexDirection::Column | diting_css::FlexDirection::ColumnReverse)
        );
    }
    children
        .into_iter()
        .filter(|&c| is_inline_level_child(dom, styles, c, live_inline))
        .count()
        >= 2
}

fn classify_mock_box_width_base(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> String {
    use diting_css::{Display, FloatSide, Length, PositionMode};
    let Some(style) = styles.get(&nid) else {
        return "null".into();
    };
    let is_pure_inline = style.display == Some(Display::Inline) && !style.display_inline_list_item;
    if is_effectively_display_contents(dom, styles, nid, live_inline)
        || is_effectively_display_none(dom, styles, nid, live_inline)
        || is_pure_inline
    {
        return "shrink".into();
    }
    if let Some(Length::Px(px)) = style.width {
        if px > 0.0 && px.is_finite() {
            return format!("{px}");
        }
    }
    if should_size_flex_row_by_content(dom, styles, nid, style, live_inline) {
        let w = intrinsic_horizontal_flex_width(dom, styles, nid, live_inline, 0);
        return format!("{w}");
    }
    // CSS 2.1 §10.3.5 (floats), §10.3.7 (absolutely/fixed positioned without
    // opposing left+right insets), and §17.5.2 (table-cell) all shrink-to-fit
    // when `width: auto` (excluding page-level landmarks other than floated
    // `<nav>` tab bars).
    let width_is_auto = matches!(style.width, None | Some(Length::Auto));
    let left_is_auto = matches!(style.left, None | Some(Length::Auto));
    let right_is_auto = matches!(style.right, None | Some(Length::Auto));
    let not_landmark = !is_mock_landmark_tag(dom, nid);
    let is_floated = matches!(style.float_side, Some(FloatSide::Left | FloatSide::Right));
    let float_shrink_target = not_landmark || is_mock_nav_tag(dom, nid);
    // CSS 2.1 §10.3.5 & §10.3.9: a multi-item floated bar (e.g. a split
    // `float: left` / `float: right` header nav container) or `inline-block` /
    // `inline-flex` horizontal bar sizes to the sum of its visible horizontal
    // children rather than expanding to 100% or collapsing to 100px.
    if width_is_auto
        && ((not_landmark
            && (style.display == Some(Display::InlineBlock) || style.display_inline_flex)
            && is_multi_item_inline_bar(dom, styles, nid, live_inline, style.display_inline_flex))
            || (is_floated
                && float_shrink_target
                && is_multi_item_inline_bar(dom, styles, nid, live_inline, false)))
    {
        let w = intrinsic_horizontal_flex_width(dom, styles, nid, live_inline, 0);
        return format!("{w}");
    }
    let oof_shrink_to_fit = matches!(
        style.position,
        Some(PositionMode::Absolute | PositionMode::Fixed)
    ) && width_is_auto
        && (left_is_auto || right_is_auto)
        && not_landmark;
    let float_or_cell_shrink = width_is_auto
        && ((is_floated && float_shrink_target)
            || (not_landmark && style.display == Some(Display::TableCell)));
    let inline_shrink = not_landmark
        && (style.display == Some(Display::InlineBlock)
            || style.display_inline_flex
            || style.display_inline_grid
            || style.display_inline_table
            || style.display_inline_list_item);
    if inline_shrink
        || oof_shrink_to_fit
        || float_or_cell_shrink
        || is_horizontal_flex_bar_item(dom, styles, nid, live_inline)
    {
        return "shrink".into();
    }
    "block".into()
}

/// CSS 2.1 §9.5.1 Rule 3: horizontal offset accumulated from own leading margin
/// plus preceding visible same-side floated siblings in the same container, so
/// consecutive `float: left` (or `float: right`) boxes sit side-by-side instead
/// of overlapping at `x = 10`.
fn preceding_same_side_float_offset(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    side: diting_css::FloatSide,
    live_inline: bool,
) -> f64 {
    use diting_css::FloatSide;
    let mut offset = styles
        .get(&nid)
        .and_then(|s| match side {
            FloatSide::Left => style_px(s.margin.left),
            FloatSide::Right => style_px(s.margin.right),
        })
        .filter(|&m| m > 0.0)
        .unwrap_or(0.0);
    let mut prev = dom.with_node(nid, |n| n.prev_sibling).flatten();
    let mut steps = 0usize;
    while let Some(sib) = prev {
        steps += 1;
        if steps > 64 {
            break;
        }
        let next_prev = dom.with_node(sib, |n| n.prev_sibling).flatten();
        let is_el = dom.with_node(sib, |n| n.is_element()).unwrap_or(false);
        if !is_el
            || is_inert_tag(dom, sib)
            || is_effectively_display_none(dom, styles, sib, live_inline)
            || is_out_of_flow(styles, sib)
        {
            prev = next_prev;
            continue;
        }
        let Some(sib_style) = styles.get(&sib) else {
            break;
        };
        if sib_style.clear_side.is_some() {
            break;
        }
        match sib_style.float_side {
            Some(s) if s == side => {
                let base = classify_mock_box_width_base(dom, styles, sib, live_inline);
                let w = match base.as_str() {
                    "shrink" | "null" => 100.0,
                    "block" => 100.0,
                    num => num.parse::<f64>().unwrap_or(100.0),
                };
                let ml = style_px(sib_style.margin.left)
                    .filter(|&m| m > 0.0)
                    .unwrap_or(0.0);
                let mr = style_px(sib_style.margin.right)
                    .filter(|&m| m > 0.0)
                    .unwrap_or(0.0);
                offset += w + ml + mr;
            }
            Some(_) => {}
            None => break,
        }
        prev = next_prev;
    }
    offset.round()
}

fn classify_mock_box_width(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> String {
    use diting_css::FloatSide;
    let Some(style) = styles.get(&nid) else {
        return classify_mock_box_width_inline(dom, styles, nid, live_inline);
    };
    let float_suffix = match style.float_side {
        Some(side @ FloatSide::Left) => {
            let off = preceding_same_side_float_offset(dom, styles, nid, side, live_inline);
            if off > 0.0 {
                format!(":fl+{off:.0}")
            } else {
                ":fl".into()
            }
        }
        Some(side @ FloatSide::Right) => {
            let off = preceding_same_side_float_offset(dom, styles, nid, side, live_inline);
            if off > 0.0 {
                format!(":fr+{off:.0}")
            } else {
                ":fr".into()
            }
        }
        None => String::new(),
    };
    let base = classify_mock_box_width_base(dom, styles, nid, live_inline);
    format!("{base}{float_suffix}")
}

pub(super) fn mock_box_width_hint(gs: &JsState, dom: &DomTree, nid: NodeId) -> String {
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let live_inline = gs.layout_burst_borrowed.get();
    if gs.layout_policy.uses_real_layout() {
        let guard = gs.layout_cache.borrow();
        guard
            .as_ref()
            .filter(|(e, _)| *e == epoch)
            .map(|(_, run)| classify_mock_box_width(dom, &run.2, nid, live_inline))
            .unwrap_or_else(|| "null".into())
    } else {
        let guard = gs.style_cache.borrow();
        guard
            .as_ref()
            .filter(|(e, _)| *e == epoch)
            .map(|(_, styles)| classify_mock_box_width(dom, styles, nid, live_inline))
            .unwrap_or_else(|| "null".into())
    }
}

fn effective_position(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> Option<diting_css::PositionMode> {
    use diting_css::PositionMode;
    if live_inline {
        if let Some(p) = inline_position_override(dom, nid) {
            return match p.as_str() {
                "static" => Some(PositionMode::Static),
                "relative" => Some(PositionMode::Relative),
                "absolute" => Some(PositionMode::Absolute),
                "fixed" => Some(PositionMode::Fixed),
                "sticky" => Some(PositionMode::Sticky),
                _ => None,
            };
        }
    }
    styles.get(&nid).and_then(|s| s.position)
}

fn is_offset_parent_node(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> bool {
    let tag_hit = dom
        .with_node(nid, |n| {
            n.as_element().is_some_and(|e| {
                matches!(e.local.as_str(), "body" | "html" | "td" | "th" | "table")
            })
        })
        .unwrap_or(false);
    if tag_hit {
        return true;
    }
    matches!(
        effective_position(dom, styles, nid, live_inline),
        Some(
            diting_css::PositionMode::Relative
                | diting_css::PositionMode::Absolute
                | diting_css::PositionMode::Fixed
                | diting_css::PositionMode::Sticky
        )
    )
}

fn style_px(len: Option<diting_css::Length>) -> Option<f64> {
    match len {
        Some(diting_css::Length::Px(px)) if px.is_finite() => Some(px as f64),
        _ => None,
    }
}

/// Estimate the vertical flow height of a visible block-level sibling under
/// `LayoutPolicy::Mock`. Empty auto-height containers collapse to `0.0`;
/// explicit pixel heights / min-heights / vertical padding are honored, and
/// non-empty auto-height blocks (including containers holding floated columns
/// cleared by a micro-clearfix) report at least the engine's standard mock row
/// height (`20.0`).
fn estimate_mock_block_height(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    root: NodeId,
    live_inline: bool,
    depth: u8,
) -> f64 {
    if depth > 4
        || is_inert_tag(dom, root)
        || is_effectively_display_none(dom, styles, root, live_inline)
        || is_out_of_flow(styles, root)
    {
        return 0.0;
    }
    if is_effectively_display_contents(dom, styles, root, live_inline) {
        let mut sum = 0.0;
        for child in dom.children(root) {
            if !is_inline_level_child(dom, styles, child, live_inline) {
                sum += estimate_mock_block_height(dom, styles, child, live_inline, depth + 1);
            }
        }
        return sum.min(2000.0);
    }
    let st = styles.get(&root);
    let pad_y = st
        .map(|s| {
            style_px(s.padding.top).unwrap_or(0.0).max(0.0)
                + style_px(s.padding.bottom).unwrap_or(0.0).max(0.0)
        })
        .unwrap_or(0.0);
    let explicit_h = if live_inline {
        inline_px_prop(dom, root, "height")
            .filter(|&h| h >= 0.0)
            .or_else(|| st.and_then(|s| style_px(s.height)).filter(|&h| h >= 0.0))
    } else {
        st.and_then(|s| style_px(s.height)).filter(|&h| h >= 0.0)
    };
    if let Some(h) = explicit_h {
        let total = (h + pad_y).min(2000.0);
        return if total > 0.0 { total } else { 0.0 };
    }
    let min_h = if live_inline {
        inline_px_prop(dom, root, "min-height")
            .filter(|&h| h > 0.0)
            .or_else(|| st.and_then(|s| style_px(s.min_height)).filter(|&h| h > 0.0))
    } else {
        st.and_then(|s| style_px(s.min_height)).filter(|&h| h > 0.0)
    }
    .unwrap_or(0.0);

    let mut has_content = false;
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        if visited >= 64 {
            break;
        }
        visited += 1;
        if cur != root {
            let is_el = dom.with_node(cur, |n| n.is_element()).unwrap_or(false);
            if is_el
                && (is_inert_tag(dom, cur)
                    || is_effectively_display_none(dom, styles, cur, live_inline)
                    || is_out_of_flow(styles, cur))
            {
                continue;
            }
        }
        let hit = dom
            .with_node(cur, |n| match &n.data {
                NodeData::Text { contents } => !contents.trim().is_empty(),
                NodeData::Element { name, .. } => matches!(
                    name.local.as_str(),
                    "img"
                        | "svg"
                        | "input"
                        | "button"
                        | "select"
                        | "textarea"
                        | "canvas"
                        | "video"
                        | "audio"
                        | "iframe"
                        | "hr"
                ),
                _ => false,
            })
            .unwrap_or(false);
        if hit {
            has_content = true;
            break;
        }
        if cur != root
            && styles.get(&cur).is_some_and(|s| {
                style_px(s.height).is_some_and(|h| h > 0.0)
                    || style_px(s.min_height).is_some_and(|h| h > 0.0)
            })
        {
            has_content = true;
            break;
        }
        let children = dom.children(cur);
        for c in children.into_iter().rev() {
            stack.push(c);
        }
    }
    if min_h > 0.0 || pad_y > 0.0 {
        let base = if has_content { 20.0 } else { 0.0 };
        (min_h.max(base + pad_y)).min(2000.0)
    } else if has_content {
        20.0
    } else {
        0.0
    }
}

/// CSSOM View §7 `HTMLElement.prototype.offsetTop` estimate under
/// `LayoutPolicy::Mock`: accumulates vertical flow offsets of visible,
/// non-empty preceding block siblings along the static ancestor chain up to
/// `offsetParent` so sticky-header scripts (`window.scrollY >= el.offsetTop`)
/// do not falsely collapse at `scrollY === 0`.
fn classify_mock_offset_top(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    live_inline: bool,
) -> f64 {
    use diting_css::PositionMode;
    let is_root_tag = dom
        .with_node(nid, |n| {
            n.as_element()
                .is_none_or(|e| matches!(e.local.as_str(), "html" | "body"))
        })
        .unwrap_or(true);
    if is_root_tag
        || is_inert_tag(dom, nid)
        || is_effectively_display_none(dom, styles, nid, live_inline)
    {
        return 0.0;
    }
    if matches!(
        effective_position(dom, styles, nid, live_inline),
        Some(PositionMode::Absolute | PositionMode::Fixed)
    ) {
        let top_px = if live_inline {
            inline_px_prop(dom, nid, "top")
                .or_else(|| styles.get(&nid).and_then(|s| style_px(s.top)))
        } else {
            styles.get(&nid).and_then(|s| style_px(s.top))
        };
        return top_px.unwrap_or(0.0).round();
    }

    let mut total = 0.0f64;
    let mut cur = nid;
    for _ in 0..16 {
        let Some(parent) = dom.with_node(cur, |n| n.parent).flatten() else {
            return 0.0;
        };
        if !dom.with_node(parent, |n| n.is_element()).unwrap_or(false) {
            return 0.0;
        }
        if is_effectively_display_none(dom, styles, parent, live_inline) {
            return 0.0;
        }
        if !is_horizontal_flex_container(styles, parent) {
            let cur_clears = styles.get(&cur).is_some_and(|s| s.clear_side.is_some());
            let mut prev = dom.with_node(cur, |n| n.prev_sibling).flatten();
            let mut steps = 0usize;
            while let Some(sib) = prev {
                steps += 1;
                if steps > 128 {
                    break;
                }
                let next_prev = dom.with_node(sib, |n| n.prev_sibling).flatten();
                let is_el = dom.with_node(sib, |n| n.is_element()).unwrap_or(false);
                if is_el
                    && !is_inert_tag(dom, sib)
                    && !is_effectively_display_none(dom, styles, sib, live_inline)
                    && !is_out_of_flow(styles, sib)
                {
                    let sib_floated = styles.get(&sib).is_some_and(|s| s.float_side.is_some());
                    let sib_blocks_cur = if sib_floated {
                        cur_clears
                    } else {
                        !is_inline_level_child(dom, styles, sib, live_inline)
                    };
                    if sib_blocks_cur {
                        total += estimate_mock_block_height(dom, styles, sib, live_inline, 0);
                    }
                }
                prev = next_prev;
            }
        }
        if let Some(pt) = styles
            .get(&parent)
            .and_then(|s| style_px(s.padding.top))
            .filter(|&p| p > 0.0)
        {
            total += pt;
        }
        if is_offset_parent_node(dom, styles, parent, live_inline) {
            return total.round();
        }
        cur = parent;
    }
    total.round()
}

pub(super) fn mock_offset_top(gs: &JsState, dom: &DomTree, nid: NodeId) -> String {
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let live_inline = gs.layout_burst_borrowed.get();
    let val = if gs.layout_policy.uses_real_layout() {
        let guard = gs.layout_cache.borrow();
        guard
            .as_ref()
            .filter(|(e, _)| *e == epoch)
            .map(|(_, run)| classify_mock_offset_top(dom, &run.2, nid, live_inline))
    } else {
        let guard = gs.style_cache.borrow();
        guard
            .as_ref()
            .filter(|(e, _)| *e == epoch)
            .map(|(_, styles)| classify_mock_offset_top(dom, styles, nid, live_inline))
    };
    val.map(|v| format!("{}", v.round()))
        .unwrap_or_else(|| "null".into())
}
