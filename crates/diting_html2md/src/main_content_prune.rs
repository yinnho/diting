//! Structural chrome, ad/widget, table-shape, and card-feed pruning helpers
//! used by [`crate::main_content`].
//!
//! Uses only HTML5/WAI-ARIA element semantics, DOM topology, text/link/control
//! ratios, and prose density — zero CSS class/ID blocklists and zero site
//! rules.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use crate::main_content::{
    LINK_DENSE_HIGH_PERCENT, LINK_DENSE_MAX_FREE_CHARS, LINK_DENSE_PERCENT, MAX_BOILERPLATE_DEPTH,
    MAX_BOILERPLATE_NODES, Stats,
};
use crate::{Dom, NodeKind};

/// Standalone `data:image/` payloads larger than this (e.g. inline base64 QR
/// codes or AVIF data-URI sources) are pruned in main-content mode while
/// keeping small icons/badges.
const LARGE_DATA_IMAGE_BYTES: usize = 512;

pub(crate) fn is_chrome_landmark<D: Dom + ?Sized>(
    dom: &D,
    node: D::NodeId,
    tag: &str,
    in_article: bool,
) -> bool {
    if matches!(tag, "nav" | "footer" | "aside") {
        return true;
    }
    if tag == "header" && !in_article {
        return true;
    }
    dom.attribute(node, "role").is_some_and(|role| {
        let role = role.trim();
        let dialog_role = tag != "dialog"
            && (role.eq_ignore_ascii_case("dialog") || role.eq_ignore_ascii_case("alertdialog"));
        dialog_role
            || [
                "navigation",
                "banner",
                "contentinfo",
                "complementary",
                "search",
                "menubar",
                "menu",
                "toolbar",
                "tablist",
                "tooltip",
                "listbox",
                "form",
            ]
            .iter()
            .any(|r| role.eq_ignore_ascii_case(r))
    })
}

/// Unambiguous ad, tracking, chrome-frame, widget, or large inline-data
/// containers suppressed in main-content mode (`full_document: true` keeps all
/// of them intact).
pub(crate) fn is_unambiguous_ad_or_tracker<D: Dom + ?Sized>(
    dom: &D,
    node: D::NodeId,
    tag: &str,
) -> bool {
    if tag == "ins" {
        return dom.attribute(node, "data-ad-client").is_some()
            || dom.attribute(node, "data-ad-slot").is_some()
            || dom.attribute(node, "data-ad-format").is_some();
    }
    if tag == "img" || tag == "source" {
        for attr in ["src", "srcset", "data-srcset"] {
            if let Some(src) = dom.attribute(node, attr).map(str::trim_start)
                && src.len() > LARGE_DATA_IMAGE_BYTES
                && src.as_bytes()[..11].eq_ignore_ascii_case(b"data:image/")
            {
                return true;
            }
        }
        return false;
    }
    if tag == "select" {
        // Multi-option dropdown widgets (country/state/variant/sort pickers)
        // are interactive controls, not main-content prose (`full_document: true`
        // keeps every `<select>` intact).
        return select_has_at_least_options(dom, node, 6);
    }
    if tag == "div" && is_textarea_mirror_wrapper(dom, node) {
        return true;
    }
    if tag != "iframe" {
        return false;
    }
    if dom
        .attribute(node, "aria-hidden")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if let Some(src) = dom.attribute(node, "src").map(str::trim)
        && (src.is_empty() || src.eq_ignore_ascii_case("about:blank"))
    {
        return true;
    }
    let width = dom.attribute(node, "width").and_then(parse_leading_uint);
    let height = dom.attribute(node, "height").and_then(parse_leading_uint);
    if width.is_some_and(|px| px <= 32) || height.is_some_and(|px| px <= 32) {
        return true;
    }
    for attr in ["title", "aria-label"] {
        if let Some(val) = dom.attribute(node, attr).map(str::trim)
            && (val.eq_ignore_ascii_case("advertisement")
                || val.eq_ignore_ascii_case("advertising")
                || val.eq_ignore_ascii_case("ad")
                || val.eq_ignore_ascii_case("3rd party ad content")
                || val.eq_ignore_ascii_case("sponsored content"))
        {
            return true;
        }
    }
    // Non-media chrome/banner sub-frames (`scrolling="no"` without
    // `allowfullscreen` that are either short banners `height <= 120` or load
    // plain `.htm`/`.html` layout frames rather than a media player).
    let scrolling_no = dom
        .attribute(node, "scrolling")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("no"));
    if scrolling_no && dom.attribute(node, "allowfullscreen").is_none() {
        if height.is_some_and(|px| px <= 120) {
            return true;
        }
        if let Some(src) = dom.attribute(node, "src") {
            let path = src
                .split(['?', '#'])
                .next()
                .unwrap_or(src)
                .to_ascii_lowercase();
            let looks_media = path.contains("player")
                || path.contains("embed")
                || path.contains("video")
                || path.contains("audio");
            if !looks_media && (path.ends_with(".htm") || path.ends_with(".html")) {
                return true;
            }
        }
    }
    false
}

/// True when a `<div>` contains ONLY a `<pre>` and a `<textarea>` as its
/// direct element children — the universal CSS auto-expanding textarea mirror
/// pattern (`<div><pre>shadow</pre><textarea></textarea></div>`) used by rich
/// Markdown/code editors to measure height, never reader content.
fn is_textarea_mirror_wrapper<D: Dom + ?Sized>(dom: &D, div: D::NodeId) -> bool {
    let mut pre_count = 0usize;
    let mut textarea_count = 0usize;
    for child in dom.children(div) {
        match dom.node_kind(child) {
            NodeKind::Element("pre") => pre_count += 1,
            NodeKind::Element("textarea") => textarea_count += 1,
            NodeKind::Text(t) if t.chars().all(char::is_whitespace) => {}
            NodeKind::Other => {}
            _ => return false,
        }
    }
    pre_count == 1 && textarea_count == 1
}

/// True when a non-code block holds purely invisible MathJax/LaTeX macro
/// preamble definitions (`>= 8` `\newcommand`/`\renewcommand`/`\DeclareMathOperator`
/// macros inside TeX delimiters with negligible non-macro prose). MathJax
/// renders macro definitions to zero pixels; emitting them pollutes reader text
/// and formula output.
pub(crate) fn is_pure_tex_macro_preamble<D: Dom + ?Sized>(
    dom: &D,
    node: D::NodeId,
    tag: &str,
) -> bool {
    if !matches!(tag, "div" | "p" | "span" | "section") {
        return false;
    }
    let mut text = String::new();
    let mut stack = vec![dom.children(node)];
    let mut visits = 0usize;
    while let Some(mut kids) = stack.pop() {
        let Some(child) = kids.next() else {
            continue;
        };
        stack.push(kids);
        visits += 1;
        if visits > 256 || text.len() > 32_768 {
            return false;
        }
        match dom.node_kind(child) {
            NodeKind::Text(t) => text.push_str(t),
            NodeKind::Element(
                "head" | "script" | "style" | "noscript" | "noframes" | "template",
            )
            | NodeKind::Other => {}
            // Never classify real content containers holding headings, links,
            // code, tables, lists, forms, or media as macro preambles.
            NodeKind::Element(
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table" | "pre" | "code" | "ul" | "ol"
                | "a" | "img" | "form" | "iframe" | "video" | "audio",
            )
            | NodeKind::Document => return false,
            NodeKind::Element(_) => {
                stack.push(dom.children(child));
            }
        }
    }
    if text.len() < 160 {
        return false;
    }
    let macros = text.matches("\\newcommand").count()
        + text.matches("\\renewcommand").count()
        + text.matches("\\DeclareMathOperator").count();
    if macros < 40 {
        return false;
    }
    // Verify almost all non-whitespace text lies inside TeX math delimiters
    // (`\(...\)`, `\[...\]`, `$$...$$`, `$...$`) rather than prose explaining
    // LaTeX macros.
    let mut outside_nonws = 0usize;
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let next_delim = [("\\(", "\\)"), ("\\[", "\\]"), ("$$", "$$"), ("$", "$")]
            .into_iter()
            .filter_map(|(open, close)| rest.find(open).map(|pos| (pos, open, close)))
            .min_by_key(|&(pos, _, _)| pos);
        let Some((pos, open, close)) = next_delim else {
            outside_nonws += rest.chars().filter(|c| !c.is_whitespace()).count();
            break;
        };
        outside_nonws += rest[..pos].chars().filter(|c| !c.is_whitespace()).count();
        let after_open = &rest[pos + open.len()..];
        let Some(end) = after_open.find(close) else {
            outside_nonws += after_open.chars().filter(|c| !c.is_whitespace()).count();
            break;
        };
        rest = &after_open[end + close.len()..];
    }
    outside_nonws <= 40
}

fn select_has_at_least_options<D: Dom + ?Sized>(
    dom: &D,
    select: D::NodeId,
    threshold: usize,
) -> bool {
    let mut count = 0usize;
    for child in dom.children(select) {
        match dom.node_kind(child) {
            NodeKind::Element("option") => {
                count += 1;
                if count >= threshold {
                    return true;
                }
            }
            NodeKind::Element("optgroup") => {
                for opt in dom.children(child) {
                    if dom.node_kind(opt) == NodeKind::Element("option") {
                        count += 1;
                        if count >= threshold {
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn parse_leading_uint(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let digits: String = trimmed.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

fn table_tbody_is_pure_link_chrome<D: Dom + ?Sized>(
    dom: &D,
    table: D::NodeId,
    stats: &HashMap<D::NodeId, Stats>,
    pruned: &HashSet<D::NodeId>,
) -> bool
where
    D::NodeId: Hash + Eq,
{
    let mut saw_tbody = false;
    let mut tbody_text = 0usize;
    let mut tbody_link = 0usize;
    for child in dom.children(table) {
        if pruned.contains(&child) {
            continue;
        }
        if dom.node_kind(child) == NodeKind::Element("tbody") {
            saw_tbody = true;
            let s = stats.get(&child).copied().unwrap_or_default();
            tbody_text = tbody_text.saturating_add(s.text);
            tbody_link = tbody_link.saturating_add(s.link);
        }
    }
    saw_tbody && tbody_text > 0 && tbody_link * 100 >= tbody_text * 90 && tbody_text >= 20
}

#[derive(Clone, Copy, Default)]
pub(crate) struct TableShape {
    pub(crate) rows: usize,
    pub(crate) max_cols: usize,
    pub(crate) has_header: bool,
    pub(crate) has_thead: bool,
    pub(crate) td_cells: usize,
}

/// Inspect a `<table>`'s direct structure (rows, max columns, presence of
/// `<th>`/`<thead>`/`<caption>`, and `<td>` count) in bounded O(rows * cols)
/// without recursing into cell descendants.
pub(crate) fn inspect_table_shape<D: Dom + ?Sized>(
    dom: &D,
    table: D::NodeId,
    pruned: &HashSet<D::NodeId>,
) -> TableShape
where
    D::NodeId: Hash + Eq,
{
    let mut shape = TableShape::default();
    let mut sections = vec![table];
    while let Some(container) = sections.pop() {
        for child in dom.children(container) {
            if pruned.contains(&child) {
                continue;
            }
            match dom.node_kind(child) {
                NodeKind::Element("caption") => shape.has_header = true,
                NodeKind::Element("thead") => {
                    shape.has_header = true;
                    shape.has_thead = true;
                    sections.push(child);
                }
                NodeKind::Element("tbody" | "tfoot") => {
                    sections.push(child);
                }
                NodeKind::Element("tr") => {
                    let mut cols = 0usize;
                    for cell in dom.children(child) {
                        if pruned.contains(&cell) {
                            continue;
                        }
                        match dom.node_kind(cell) {
                            NodeKind::Element("th") => {
                                shape.has_header = true;
                                cols += 1;
                            }
                            NodeKind::Element("td") => {
                                shape.td_cells += 1;
                                cols += 1;
                            }
                            _ => {}
                        }
                    }
                    if cols > 0 {
                        shape.rows += 1;
                        if cols > shape.max_cols {
                            shape.max_cols = cols;
                        }
                    }
                }
                _ => {}
            }
            if shape.rows >= 64 {
                break;
            }
        }
    }
    shape
}

/// True when a header-only `<table>` (`<thead>` with zero `<td>` data cells)
/// is immediately followed by another `<table>` (split header/body grid).
fn followed_by_sibling_table<D: Dom + ?Sized>(
    dom: &D,
    table: D::NodeId,
    pruned: &HashSet<D::NodeId>,
) -> bool
where
    D::NodeId: Hash + Eq,
{
    let mut next = dom.next_sibling(table);
    while let Some(sib) = next {
        if !pruned.contains(&sib) {
            match dom.node_kind(sib) {
                NodeKind::Element("table") => return true,
                NodeKind::Text(t) if t.chars().all(char::is_whitespace) => {}
                NodeKind::Other => {}
                _ => return false,
            }
        }
        next = dom.next_sibling(sib);
    }
    false
}

/// A genuine data table has >= 2 rows and structured columns with real non-link
/// values (`link < 60%`). Link-directory / file-listing / navbox tables
/// (`link >= 60%`) are excluded so they can still be pruned cleanly.
pub(crate) fn is_semantic_data_table<D: Dom + ?Sized>(
    dom: &D,
    table: D::NodeId,
    s: Stats,
    pruned: &HashSet<D::NodeId>,
) -> bool
where
    D::NodeId: Hash + Eq,
{
    if crate::table::is_presentational(dom, table) || s.text == 0 {
        return false;
    }
    let shape = inspect_table_shape(dom, table, pruned);
    if shape.rows == 0 || shape.max_cols == 0 {
        return false;
    }
    if shape.rows == 1 && !shape.has_header {
        return false;
    }
    if shape.rows == 1 && shape.has_thead && shape.td_cells == 0 {
        return false;
    }
    let (eff_text, eff_link) = if s.free() >= 150 {
        (s.text, s.link)
    } else {
        s.effective_link_weight()
    };
    // Headerless tables with >= 40% link text are typically navigation/directory
    // or contact/footer link grids rather than data tables.
    if !shape.has_header && eff_link * 100 >= eff_text * LINK_DENSE_PERCENT {
        return false;
    }
    if eff_link * 100 >= eff_text * 60 && s.text >= 80 {
        return false;
    }
    (shape.has_header && shape.rows >= 2)
        || (shape.rows >= 2 && shape.max_cols >= 2 && s.free() >= 20)
}

/// True when a `<ul>` is structurally a related-articles / card-feed list:
/// `>= 3` `<li>` items where `>= 75%` are compact navigation cards (carrying a
/// linked heading `<h2..h6><a>` or a linked thumbnail `<a><img></a>` without
/// multi-paragraph prose bodies).
fn is_linked_card_feed_list<D: Dom + ?Sized>(
    dom: &D,
    list: D::NodeId,
    stats: &HashMap<D::NodeId, Stats>,
    pruned: &HashSet<D::NodeId>,
) -> bool
where
    D::NodeId: Hash + Eq,
{
    let mut items = 0usize;
    let mut card_items = 0usize;
    for child in dom.children(list) {
        if pruned.contains(&child) {
            continue;
        }
        if dom.node_kind(child) != NodeKind::Element("li") {
            continue;
        }
        let s = stats.get(&child).copied().unwrap_or_default();
        if s.text == 0 && s.images == 0 {
            continue;
        }
        items += 1;
        let compact_card = s.p_blocks <= 1
            && s.free() <= 300
            && (s.has_linked_heading || (s.linked_images > 0 && s.free() <= 160));
        if compact_card {
            card_items += 1;
        }
    }
    items >= 3 && card_items * 4 >= items * 3
}

/// True when a `<div>`/`<section>` is structurally a repeated card grid
/// (`>= 4` direct `<div>`/`<article>` children of which `>= 75%` are compact
/// navigation cards with linked thumbnails or linked headings).
fn is_linked_card_grid_container<D: Dom + ?Sized>(
    dom: &D,
    container: D::NodeId,
    stats: &HashMap<D::NodeId, Stats>,
    pruned: &HashSet<D::NodeId>,
) -> bool
where
    D::NodeId: Hash + Eq,
{
    let mut cards = 0usize;
    let mut total_blocks = 0usize;
    for child in dom.children(container) {
        if pruned.contains(&child) {
            continue;
        }
        let NodeKind::Element(ctag) = dom.node_kind(child) else {
            continue;
        };
        let s = stats.get(&child).copied().unwrap_or_default();
        if s.text == 0 && s.images == 0 {
            continue;
        }
        if matches!(ctag, "h2" | "h3" | "h4" | "h5" | "h6") && s.text <= 60 {
            // Section heading introducing the card grid (e.g. "Recommended").
            continue;
        }
        total_blocks += 1;
        if matches!(ctag, "div" | "article" | "section")
            && s.p_blocks <= 1
            && s.free() <= 220
            && (s.has_linked_heading || s.linked_images > 0)
        {
            cards += 1;
        }
    }
    total_blocks >= 4 && cards * 4 >= total_blocks * 3
}

pub(crate) fn prune_dense_boilerplate<D: Dom + ?Sized>(
    dom: &D,
    scope: D::NodeId,
    stats: &HashMap<D::NodeId, Stats>,
    pruned: &mut HashSet<D::NodeId>,
) where
    D::NodeId: Hash + Eq,
{
    let scope_s = stats.get(&scope).copied().unwrap_or_default();
    let scope_text = scope_s.text;
    let mut work = vec![(scope, 0usize)];
    let mut work_steps = 0usize;
    while let Some((id, depth)) = work.pop() {
        if depth >= MAX_BOILERPLATE_DEPTH {
            continue;
        }
        for child in dom.children(id) {
            work_steps += 1;
            if work_steps > MAX_BOILERPLATE_NODES {
                break;
            }
            let NodeKind::Element(tag) = dom.node_kind(child) else {
                continue;
            };
            if pruned.contains(&child) {
                continue;
            }
            let s = stats.get(&child).copied().unwrap_or_default();
            // WAI-ARIA 1.2 §6.5: substantive block subtrees (`>= 60` chars,
            // non-math) explicitly marked `aria-hidden="true"` are offscreen
            // drawers, closed modals, or duplicate carousel clones, while tiny
            // visual abbreviations inside tables/headings stay intact.
            if matches!(
                tag,
                "div" | "section" | "ul" | "ol" | "dl" | "form" | "table" | "p"
            ) && s.text >= 60
                && !s.math
                && dom
                    .attribute(child, "aria-hidden")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            {
                pruned.insert(child);
                continue;
            }
            // WAI-ARIA 1.2 §5.3.4: a secondary `<div role="document">` (not
            // holding `<h1>` and smaller than half the scope) is an embedded
            // modal-dialog content wrapper (Bootstrap/Video.js/StackOverflow
            // citation, login, embed, or settings dialogs), never the page body.
            if tag == "div"
                && !s.has_h1
                && dom
                    .attribute(child, "role")
                    .is_some_and(|r| r.trim().eq_ignore_ascii_case("document"))
                && (scope_text == 0 || s.text.saturating_mul(2) < scope_text)
            {
                pruned.insert(child);
                continue;
            }
            if tag == "a" {
                // Drop hollow `<a href>` icon/spacer anchors that carry zero
                // text, zero images, zero math, and zero accessible label
                // (they would otherwise emit bare `[](url)` noise).
                if s.text == 0
                    && s.images == 0
                    && !s.math
                    && !s.code
                    && crate::content::fallback_text(dom, child, 64).is_none()
                {
                    pruned.insert(child);
                }
                continue;
            }
            let candidate = matches!(
                tag,
                "div"
                    | "ul"
                    | "ol"
                    | "section"
                    | "dl"
                    | "p"
                    | "span"
                    | "table"
                    | "center"
                    | "form"
                    | "li"
            );
            if s.text == 0 {
                if (matches!(tag, "form" | "table") && s.controls > 0)
                    || (candidate
                        && !s.code
                        && !s.math
                        && !s.data_table
                        && (s.linked_images >= 2 || s.empty_links >= 2)
                        && s.images == s.linked_images)
                {
                    pruned.insert(child);
                }
                continue;
            }
            // Never let a single boilerplate hit wipe >= 85% of a large
            // link-directory/TOC page whose primary body IS a list of links.
            if scope_text >= 5000 && s.text * 100 >= scope_text * 85 {
                work.push((child, depth + 1));
                continue;
            }
            if candidate && !s.code && !s.math {
                let free = s.free();
                // Only add virtual weight for linked images / empty icon links
                // when the block itself has no real prose paragraphs; otherwise
                // let traversal descend and prune the inner share/gallery block.
                let (eff_text, eff_link) = if s.p_blocks == 0 && s.prose < 120 {
                    s.effective_link_weight()
                } else {
                    (s.text, s.link)
                };
                if tag == "table" {
                    let shape = inspect_table_shape(dom, child, pruned);
                    // Search/form chrome tables (including 1-row header+search
                    // banners), 1-row link-dense breadcrumb tables, and
                    // empty-body header-only ghost tables.
                    let search_form_table =
                        (s.controls >= 1 && s.p_blocks == 0 && free <= 25 && s.text <= 40)
                            || (shape.rows == 1
                                && !shape.has_header
                                && s.controls >= 2
                                && s.p_blocks == 0
                                && free <= 160);
                    let breadcrumb_table = shape.rows == 1
                        && !shape.has_header
                        && ((eff_link * 100 >= eff_text * LINK_DENSE_PERCENT && free <= 50)
                            || (s.links >= 2 && s.text <= 60 && free <= 30));
                    let empty_ghost_table = shape.rows == 1
                        && shape.has_thead
                        && shape.td_cells == 0
                        && !followed_by_sibling_table(dom, child, pruned);
                    // Link-directory / file-listing / navbox tables (>= 60% anchor
                    // text) and non-data link-dense layout tables (>= 40%, free < 600)
                    // are navigation/footer chrome, not prose data tables.
                    let link_table = eff_link * 100 >= eff_text * 60 && s.text >= 100;
                    let dense_layout_table = !s.data_table
                        && eff_link * 100 >= eff_text * LINK_DENSE_PERCENT
                        && free < LINK_DENSE_MAX_FREE_CHARS
                        && s.text >= 12;
                    let empty_link_tbody =
                        table_tbody_is_pure_link_chrome(dom, child, stats, pruned);
                    if search_form_table
                        || breadcrumb_table
                        || empty_ghost_table
                        || link_table
                        || dense_layout_table
                        || empty_link_tbody
                    {
                        pruned.insert(child);
                        continue;
                    }
                    work.push((child, depth + 1));
                    continue;
                }
                if s.data_table || (s.has_h1 && s.p_blocks >= 1) {
                    work.push((child, depth + 1));
                    continue;
                }
                let has_link_mass = s.links >= 2 || s.text >= 12;
                let min_mass = s.text >= 12 || eff_text >= 48;
                let dense_40 = has_link_mass && eff_link * 100 >= eff_text * LINK_DENSE_PERCENT;
                let dense_65 =
                    has_link_mass && eff_link * 100 >= eff_text * LINK_DENSE_HIGH_PERCENT;
                let high_link_chrome = dense_65 && s.p_blocks == 0 && min_mass;
                // Do not let moderate (40–64%) link density nuke a layout
                // wrapper `<div>`/`<section>` that holds multi-paragraph prose
                // beside a sidebar; descend so the sidebar itself is pruned.
                let wrapper_holds_prose = matches!(tag, "div" | "section" | "center")
                    && s.p_blocks >= 2
                    && s.prose >= 250;
                let moderate_link_chrome = dense_40
                    && !wrapper_holds_prose
                    && free < LINK_DENSE_MAX_FREE_CHARS
                    && min_mass
                    && !(tag == "p" && free >= 100 && s.punct >= 2);
                let list_like =
                    matches!(tag, "ul" | "ol") && dense_40 && min_mass && s.p_blocks == 0;
                // Secondary related-stories / recommended-reading card feeds
                // (`<ul>` of `>= 3` compact link-cards, or `<div>`/`<section>`
                // grid of `>= 4` compact link-cards), pruned ONLY when
                // substantive prose exists outside and the block is not itself
                // a long low-link discussion/reference section.
                let outside_has_prose = scope_s.prose.saturating_sub(s.prose) >= 150
                    || (scope_s.has_h1 && !s.has_h1 && scope_s.free().saturating_sub(free) >= 120);
                let not_long_prose_feed = !(free >= 1500 && s.link * 100 < s.text * 25);
                let card_feed_list = tag == "ul"
                    && !s.has_h1
                    && outside_has_prose
                    && not_long_prose_feed
                    && is_linked_card_feed_list(dom, child, stats, pruned);
                let card_grid_block = matches!(tag, "div" | "section")
                    && !s.has_h1
                    && outside_has_prose
                    && not_long_prose_feed
                    && is_linked_card_grid_container(dom, child, stats, pruned);
                let link_strip = s.links >= 6
                    && s.p_blocks == 0
                    && free < s.links.saturating_mul(14)
                    && s.prose < 120;
                let secondary_form = tag == "form"
                    && !s.has_h1
                    && (scope_text == 0 || s.text.saturating_mul(2) < scope_text);
                let chrome_form = secondary_form
                    && ((s.controls >= 2 && s.p_blocks == 0 && s.prose < 200 && free < 400)
                        || (s.controls >= 3 && free < s.controls.saturating_mul(180))
                        || (s.has_textarea && s.controls >= 2 && free < 1200));
                let widget_block = s.controls >= 6
                    && s.p_blocks == 0
                    && s.prose < 120
                    && free < s.controls.saturating_mul(24);
                if high_link_chrome
                    || moderate_link_chrome
                    || list_like
                    || card_feed_list
                    || card_grid_block
                    || link_strip
                    || chrome_form
                    || widget_block
                {
                    pruned.insert(child);
                    continue;
                }
            }
            work.push((child, depth + 1));
        }
    }
}
