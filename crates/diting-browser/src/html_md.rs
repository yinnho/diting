//! HTML → Markdown adapter over `htmlq` backed by [`diting_html2md`].
//!
//! Replaces the ad-hoc converter with a thin `diting_html2md::Dom` adapter
//! over `crate::htmlq::Html`, keeping `parse_html` and `parse_main_html`
//! (chrome-pruned Tier 1 extraction with 200-char / 20% fallback) intact.

use std::collections::{HashMap, HashSet};

use crate::htmlq::{Element, Html, Node, Selector};
use diting_html2md::{
    parse_srcset, prune_boilerplate, resource_url_attributes, Converter, Dom, NodeKind, Options,
    Pruned,
};
use ego_tree::{NodeId, NodeRef};
use serde::{Deserialize, Serialize};
use url::Url;

/// One structured HTML `<table>` extracted as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedTable {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// One deduplicated reference link produced by citation-mode Markdown (`[text][1]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchReference {
    pub id: usize,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// One heading-aware Markdown chunk for RAG / retrieval pipelines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchChunk {
    pub index: usize,
    pub heading_path: Vec<String>,
    pub text: String,
    pub char_count: usize,
}

impl From<diting_html2md::LinkReference> for FetchReference {
    fn from(r: diting_html2md::LinkReference) -> Self {
        Self {
            id: r.id,
            url: r.url,
            title: r.title,
        }
    }
}

impl From<diting_html2md::MarkdownChunk> for FetchChunk {
    fn from(c: diting_html2md::MarkdownChunk) -> Self {
        Self {
            index: c.index,
            heading_path: c.heading_path,
            text: c.text,
            char_count: c.char_count,
        }
    }
}

/// Convert an HTML document (or fragment) to markdown.
#[cfg(test)]
pub fn parse_html(html: &str) -> String {
    parse_html_with_base(html, None)
}

/// Convert an HTML document (or fragment) to markdown, resolving relative links
/// and media URLs against `<base href>` and `base_url` (HTML5 §4.2.3).
#[cfg(test)]
pub fn parse_html_with_base(html: &str, base_url: Option<&Url>) -> String {
    parse_html_filtered(html, base_url, &[], false)
}

/// Convert an HTML document to markdown while pruning unambiguous HTML5 /
/// WAI-ARIA page chrome (`<nav>`, `<footer>`, `<aside>`, top-level `<header>`,
/// and `navigation`/`banner`/`contentinfo`/`complementary`/`search` landmarks).
/// Falls back to [`parse_html`] when pruning would leave fewer than 200 chars
/// or less than 20% of the full document text so small or unconventional pages
/// never lose their content.
#[cfg(test)]
pub fn parse_main_html(html: &str) -> String {
    parse_main_html_filtered(html, None, &[], false)
}

/// Resolve the document's effective base URL per HTML5 §4.2.3 (first
/// `<base href>` in `<head>`, resolved against `fallback_base`).
pub(crate) fn effective_document_base(doc: &Html, fallback_base: Option<&Url>) -> Option<Url> {
    if let Ok(sel) = Selector::parse("head base[href], base[href]") {
        if let Some(el) = doc.select(&sel).next() {
            if let Some(raw) = el
                .value()
                .attr("href")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(resolved) = fallback_base
                    .and_then(|b| b.join(raw).ok())
                    .or_else(|| Url::parse(raw).ok())
                {
                    return Some(resolved);
                }
            }
        }
    }
    fallback_base.cloned()
}

/// Convert an HTML document to markdown with landmark chrome pruning, optional
/// `exclude_selectors` removal, and optional numbered-citation link folding.
pub fn parse_main_html_filtered(
    html: &str,
    base_url: Option<&Url>,
    exclude_selectors: &[String],
    reference_links: bool,
) -> String {
    let pruned = parse_html_with_options(html, true, base_url, exclude_selectors, reference_links);
    let pruned_len = pruned.trim().chars().count();
    if pruned_len >= 200 {
        let full =
            parse_html_with_options(html, false, base_url, exclude_selectors, reference_links);
        let full_len = full.trim().chars().count();
        if full_len == 0 || pruned_len * 5 >= full_len {
            return pruned;
        }
        return full;
    }
    parse_html_with_options(html, false, base_url, exclude_selectors, reference_links)
}

/// Convert an HTML document (or fragment) to markdown with explicit options.
pub fn parse_html_filtered(
    html: &str,
    base_url: Option<&Url>,
    exclude_selectors: &[String],
    reference_links: bool,
) -> String {
    parse_html_with_options(html, false, base_url, exclude_selectors, reference_links)
}

fn parse_html_with_options(
    html: &str,
    strip_chrome: bool,
    base_url: Option<&Url>,
    exclude_selectors: &[String],
    reference_links: bool,
) -> String {
    let doc = Html::parse_document(html);
    let eff_base = effective_document_base(&doc, base_url);
    let resolved_urls = collect_resolved_urls(&doc, eff_base.as_ref());
    let dom = HtmlqDom {
        doc: &doc,
        strip_chrome,
        resolved_urls,
    };
    let root = doc.tree.root().id();
    let converter = Converter::new(Options {
        hoist_fences: true,
        reference_links,
        ..Options::default()
    });
    let mut hidden: HashSet<NodeId> = if strip_chrome {
        prune_boilerplate(&dom, root, false)
    } else {
        HashSet::new()
    };
    for raw_sel in exclude_selectors {
        let trimmed = raw_sel.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(sel) = Selector::parse(trimmed) {
            for el in doc.select(&sel) {
                hidden.insert(el.id());
            }
        }
    }
    let out = if hidden.is_empty() {
        converter.convert(&dom, root)
    } else {
        converter.convert(&Pruned::new(&dom, hidden), root)
    };
    if out.is_empty() {
        String::new()
    } else if out.ends_with('\n') {
        out
    } else {
        out + "\n"
    }
}

/// Extract structured JSON tables from HTML `<table>` elements (top-level tables
/// only; skips empty layout tables with no text cells).
pub fn extract_tables_json(html: &str) -> Vec<ExtractedTable> {
    let doc = Html::parse_document(html);
    let Ok(table_sel) = Selector::parse("table") else {
        return Vec::new();
    };
    let Ok(tr_sel) = Selector::parse("tr") else {
        return Vec::new();
    };
    let Ok(cell_sel) = Selector::parse("th, td") else {
        return Vec::new();
    };
    let Ok(cap_sel) = Selector::parse("caption") else {
        return Vec::new();
    };

    let collapse_ws =
        |raw: &str| -> String { raw.split_whitespace().collect::<Vec<_>>().join(" ") };

    let mut out = Vec::new();
    for table in doc.select(&table_sel) {
        // Skip nested tables so inner cells aren't double-counted.
        if has_ancestor_tag(*table, &["table"]) {
            continue;
        }
        let caption = table
            .select(&cap_sel)
            .find(|c| {
                let mut cur = c.parent();
                while let Some(p) = cur {
                    if p.id() == table.id() {
                        return true;
                    }
                    if p.value()
                        .as_element()
                        .is_some_and(|e| &*e.name.local == "table")
                    {
                        return false;
                    }
                    cur = p.parent();
                }
                false
            })
            .map(|c| collapse_ws(&c.text().collect::<Vec<_>>().join(" ")))
            .filter(|s| !s.is_empty());

        let mut headers: Vec<String> = Vec::new();
        let mut rows: Vec<Vec<String>> = Vec::new();

        for tr in table.select(&tr_sel) {
            // Only rows directly belonging to this table (not a nested table).
            let mut owner_is_this = false;
            let mut cur = tr.parent();
            while let Some(p) = cur {
                if p.id() == table.id() {
                    owner_is_this = true;
                    break;
                }
                if p.value()
                    .as_element()
                    .is_some_and(|e| &*e.name.local == "table")
                {
                    break;
                }
                cur = p.parent();
            }
            if !owner_is_this {
                continue;
            }
            let in_thead = has_ancestor_tag(*tr, &["thead"]);
            let mut cells: Vec<(bool, String)> = Vec::new();
            for cell in tr.select(&cell_sel) {
                if cell.parent().is_none_or(|p| p.id() != tr.id()) {
                    continue;
                }
                let is_th = cell.value().name() == "th";
                let txt = collapse_ws(&cell.text().collect::<Vec<_>>().join(" "));
                cells.push((is_th, txt));
            }
            if cells.is_empty() || cells.iter().all(|(_, t)| t.is_empty()) {
                continue;
            }
            let all_th = cells.iter().all(|(is_th, _)| *is_th);
            let vals: Vec<String> = cells.into_iter().map(|(_, t)| t).collect();
            if headers.is_empty() && rows.is_empty() && (in_thead || all_th) {
                headers = vals;
            } else {
                rows.push(vals);
            }
        }
        if !headers.is_empty() || !rows.is_empty() {
            out.push(ExtractedTable {
                caption,
                headers,
                rows,
            });
        }
    }
    out
}

/// Extract deduplicated absolute `http://` / `https://` URLs from `<a href>`
/// tags, resolving relative links against `<base href>` and `base_url`.
pub fn extract_links(html: &str, base_url: Option<&Url>) -> Vec<String> {
    let doc = Html::parse_document(html);
    let eff_base = effective_document_base(&doc, base_url);
    let Ok(a_sel) = Selector::parse("a[href]") else {
        return Vec::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut links: Vec<String> = Vec::new();
    const MAX_LINKS: usize = 5_000;
    for el in doc.select(&a_sel) {
        if links.len() >= MAX_LINKS {
            break;
        }
        let Some(raw) = el.value().attr("href").map(str::trim) else {
            continue;
        };
        if raw.is_empty() || raw.starts_with('#') {
            continue;
        }
        let resolved = eff_base
            .as_ref()
            .and_then(|b| b.join(raw).ok())
            .or_else(|| Url::parse(raw).ok());
        let Some(mut u) = resolved else {
            continue;
        };
        if !matches!(u.scheme(), "http" | "https") {
            continue;
        }
        u.set_fragment(None);
        let s = u.to_string();
        if seen.insert(s.clone()) {
            links.push(s);
        }
    }
    links
}

struct HtmlqDom<'a> {
    doc: &'a Html,
    strip_chrome: bool,
    resolved_urls: HashMap<(NodeId, &'static str), String>,
}

impl<'a> HtmlqDom<'a> {
    fn is_skipped(&self, node: NodeRef<'a, Node>) -> bool {
        if let Node::Element(el) = node.value() {
            let tag = el.name.local.as_ref();
            if is_non_rendered_element(tag, el) {
                return true;
            }
            if self.strip_chrome && is_page_chrome(tag, el, node) {
                return true;
            }
        }
        false
    }

    fn next_retained(&self, mut node: Option<NodeRef<'a, Node>>) -> Option<NodeId> {
        while let Some(cur) = node {
            if !self.is_skipped(cur) {
                return Some(cur.id());
            }
            node = cur.next_sibling();
        }
        None
    }
}

impl Dom for HtmlqDom<'_> {
    type NodeId = NodeId;

    fn node_kind(&self, id: Self::NodeId) -> NodeKind<'_> {
        let Some(node) = self.doc.tree.get(id) else {
            return NodeKind::Other;
        };
        if self.is_skipped(node) {
            return NodeKind::Other;
        }
        match node.value() {
            Node::Document | Node::Fragment => NodeKind::Document,
            Node::Element(el) => NodeKind::Element(&el.name.local),
            Node::Text(text) => NodeKind::Text(text),
            Node::Doctype(_) | Node::Comment(_) | Node::ProcessingInstruction(_) => NodeKind::Other,
        }
    }

    fn first_child(&self, id: Self::NodeId) -> Option<Self::NodeId> {
        let node = self.doc.tree.get(id)?;
        self.next_retained(node.first_child())
    }

    fn next_sibling(&self, id: Self::NodeId) -> Option<Self::NodeId> {
        let node = self.doc.tree.get(id)?;
        self.next_retained(node.next_sibling())
    }

    fn attribute(&self, id: Self::NodeId, name: &str) -> Option<&str> {
        if let Some(static_key) = static_url_attr_key(name) {
            if let Some(resolved) = self.resolved_urls.get(&(id, static_key)) {
                return Some(resolved.as_str());
            }
        }
        let node = self.doc.tree.get(id)?;
        node.value().as_element()?.attr(name)
    }
}

/// HTML5 UA non-rendered elements (`<head>`, `<script>`, `<style>`, `<noscript>`,
/// `<template>`, `[hidden]:not([hidden="until-found" i])`, closed `<dialog>`,
/// `[popover]`, and inline `display: none` / `visibility: hidden`).
fn is_non_rendered_element(tag: &str, el: &Element) -> bool {
    if matches!(tag, "head" | "script" | "style" | "noscript" | "template") {
        return true;
    }
    if let Some(h) = el.attr("hidden") {
        if !h.trim().eq_ignore_ascii_case("until-found") {
            return true;
        }
    }
    if tag == "dialog" && el.attr("open").is_none() {
        return true;
    }
    if el.attr("popover").is_some() {
        return true;
    }
    if el.attr("style").is_some_and(has_inline_hidden_style) {
        return true;
    }
    false
}

fn has_inline_hidden_style(style: &str) -> bool {
    style.split(';').any(|decl| {
        let Some((prop, val)) = decl.split_once(':') else {
            return false;
        };
        let p = prop.trim();
        let v = val
            .trim()
            .strip_suffix("!important")
            .unwrap_or(val.trim())
            .trim();
        (p.eq_ignore_ascii_case("display") && v.eq_ignore_ascii_case("none"))
            || (p.eq_ignore_ascii_case("visibility")
                && (v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse")))
    })
}

/// Unambiguous HTML5 / WAI-ARIA structural page chrome skipped by
/// [`parse_main_html`] (zero site/CMS class or ID allowlists).
fn is_page_chrome(tag: &str, el: &Element, node: NodeRef<'_, Node>) -> bool {
    if matches!(tag, "nav" | "footer" | "aside") {
        return true;
    }
    if tag == "header" && !has_ancestor_tag(node, &["article", "main"]) {
        return true;
    }
    if let Some(role) = el.attr("role") {
        let role = role.trim();
        if role.eq_ignore_ascii_case("navigation")
            || role.eq_ignore_ascii_case("banner")
            || role.eq_ignore_ascii_case("contentinfo")
            || role.eq_ignore_ascii_case("complementary")
            || role.eq_ignore_ascii_case("search")
        {
            return true;
        }
    }
    false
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

pub(crate) fn resolve_url_against(raw: &str, base: Option<&Url>) -> Option<String> {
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

fn collect_resolved_urls(
    doc: &Html,
    base: Option<&Url>,
) -> HashMap<(NodeId, &'static str), String> {
    let mut out = HashMap::new();
    let Some(base) = base else {
        return out;
    };
    for node in doc.tree.nodes() {
        let Some(el) = node.value().as_element() else {
            continue;
        };
        let tag = el.name.local.as_ref();
        for attr_name in resource_url_attributes(tag) {
            let Some(raw) = el.attr(attr_name) else {
                continue;
            };
            let resolved = if attr_name == "srcset" || attr_name == "data-srcset" {
                resolve_srcset_against(raw, Some(base))
            } else {
                resolve_url_against(raw, Some(base))
            };
            if let Some(abs) = resolved {
                out.insert((node.id(), attr_name), abs);
            }
        }
    }
    out
}

fn has_ancestor_tag(node: NodeRef<'_, Node>, tags: &[&str]) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if let Some(el) = p.value().as_element() {
            if tags.contains(&&*el.name.local) {
                return true;
            }
        }
        cur = p.parent();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{parse_html, parse_html_with_base, parse_main_html};
    use url::Url;

    #[test]
    fn headings_are_atx() {
        let md = parse_html("<h1>Title</h1><h2>Sub</h2><h3>Deep</h3>");
        assert_eq!(md, "# Title\n\n## Sub\n\n### Deep\n");
    }

    #[test]
    fn links_and_images_keep_their_targets() {
        let md = parse_html(
            r#"<p><a href="https://a.test/x">go <b>there</b></a> and <a href="/rel">plain</a></p>
               <img src="pic.png" alt="a pic" title="the pic">"#,
        );
        assert_eq!(
            md,
            "[go **there**](https://a.test/x) and [plain](/rel)\n\n![a pic](pic.png \"the pic\")\n"
        );
    }

    #[test]
    fn nested_lists_keep_order_and_indent() {
        let md = parse_html(
            "<ul><li>one</li><li>two<ol><li>two.a</li><li>two.b</li></ol></li><li>three</li></ul>",
        );
        assert_eq!(md, "- one\n- two\n  1. two.a\n  2. two.b\n- three\n");
    }

    #[test]
    fn code_blocks_fence_with_language_class() {
        let md = parse_html(
            "<pre><code class=\"language-rust\">fn main() {\n    println!(\"hi\");\n}\n</code></pre>",
        );
        assert_eq!(md, "```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n");
    }

    #[test]
    fn inline_code_stays_on_one_line() {
        let md = parse_html("<p>use <code>x &amp; y</code> here</p>");
        assert_eq!(md, "use `x & y` here\n");
    }

    #[test]
    fn tables_become_gfm_pipes() {
        let md = parse_html(
            "<table><tr><th>k</th><th>v</th></tr><tr><td>a|b</td><td>1</td></tr></table>",
        );
        assert_eq!(md, "| k | v |\n| --- | --- |\n| a\\|b | 1 |\n");
    }

    #[test]
    fn skipped_tags_vanish() {
        let md = parse_html("<div><script>evil()</script><style>a{}</style><p>kept</p></div>");
        assert_eq!(md, "kept\n");
    }

    #[test]
    fn layout_and_chrome_tables_unwrap_or_prune_cleanly() {
        let md = parse_html(
            "<table role=\"presentation\"><tr><td>Prev</td><td>Next</td></tr></table>\
             <table><tr><td></td><td></td></tr></table>",
        );
        assert!(!md.contains("| --- |"));
        assert!(md.contains("Prev"));
        assert!(md.contains("Next"));

        let article = "Main article prose. ".repeat(16);
        let main = parse_main_html(&format!(
            "<html><body><nav><a href=\"/\">Home</a></nav>\
             <article><p>{article}</p></article>\
             <aside><table><tr><th>S</th><th>M</th></tr><tr><td>1</td><td>2</td></tr></table></aside>\
             <footer>Copyright 2026</footer></body></html>"
        ));
        assert!(main.contains("Main article prose."));
        assert!(!main.contains("[Home](/)"));
        assert!(!main.contains("| --- |"));
        assert!(!main.contains("Copyright 2026"));
    }

    #[test]
    fn streaming_link_does_not_duplicate_img_alt_and_text() {
        let md = parse_html(
            r#"<a href="/p/1"><img src="/img.jpg" alt="Chaz Kangeroo Hoodie"><span>Chaz Kangeroo Hoodie</span> <span>$52</span></a>"#,
        );
        assert!(md.contains("![Chaz Kangeroo Hoodie](/img.jpg)"));
        assert!(!md.contains("Chaz Kangeroo Hoodie Chaz Kangeroo Hoodie"));
    }

    #[test]
    fn aria_grid_stays_flow_text_and_headless_table_converts_cleanly() {
        // Moli-aligned: `<div role="grid">` is NOT forced into a GFM pipe table
        // (auxiliary checkbox/action columns break strict column-count matchers;
        // flow text preserves row/cell boundaries for plain-row extraction).
        let md = parse_html(
            r#"<div role="grid">
                <div role="row">
                    <div role="columnheader">Pkg</div>
                    <div role="columnheader">Ver</div>
                </div>
                <div role="row">
                    <div role="gridcell">diting</div>
                    <div role="gridcell">0.12.1</div>
                </div>
            </div>"#,
        );
        assert!(md.contains("Pkg") && md.contains("diting"), "{md}");
        assert!(!md.contains("| Pkg | Ver |"), "{md}");

        let headless =
            parse_html("<table><tr><td>A</td><td>1</td></tr><tr><td>B</td><td>2</td></tr></table>");
        assert!(
            headless.contains("|  |  |\n| --- | --- |\n| A | 1 |\n| B | 2 |"),
            "{headless}"
        );
    }

    #[test]
    fn base_href_and_fallback_base_resolve_relative_urls_and_srcset() {
        let fallback = Url::parse("https://docs.example.com/guide/intro.html").unwrap();
        let md = parse_html_with_base(
            r##"<html><head><base href="/v2/reference/"></head><body>
               <p><a href="api.html">API</a> and <a href="#sec">Jump</a></p>
               <img srcset="sm.png 1x, lg.png 2x" alt="Diagram">
            </body></html>"##,
            Some(&fallback),
        );
        assert!(
            md.contains("[API](https://docs.example.com/v2/reference/api.html)"),
            "expected <base href> link resolution, got: {md}"
        );
        assert!(
            md.contains("[Jump](#sec)"),
            "expected fragment link preserved, got: {md}"
        );
        assert!(
            md.contains("![Diagram](https://docs.example.com/v2/reference/lg.png)"),
            "expected srcset candidate resolved against <base href>, got: {md}"
        );
    }

    #[test]
    fn html5_hidden_closed_dialog_and_popover_are_suppressed_without_class_heuristics() {
        let prose = "Visible article body content. ".repeat(12);
        let md = parse_main_html(&format!(
            r#"<html><body>
               <article>
                 <p>{prose}</p>
                 <div class="navbox" id="comments"> Class-named content stays intact </div>
                 <div hidden>Hidden attr text</div>
                 <div hidden="until-found">Until-found text stays</div>
                 <dialog>Closed dialog text</dialog>
                 <dialog open>Open dialog text</dialog>
                 <div popover="auto">Closed popover text</div>
               </article>
            </body></html>"#
        ));
        assert!(md.contains("Class-named content stays intact"), "{md}");
        assert!(md.contains("Until-found text stays"), "{md}");
        assert!(md.contains("Open dialog text"), "{md}");
        assert!(!md.contains("Hidden attr text"), "{md}");
        assert!(!md.contains("Closed dialog text"), "{md}");
        assert!(!md.contains("Closed popover text"), "{md}");
    }

    #[test]
    fn filtered_markdown_drops_exclude_selectors_and_folds_citations() {
        let html = r#"<html><body>
            <div class="ads"><a href="https://ads.example/click">Buy now</a></div>
            <main>
              <p>Read <a href="/docs/start">Start</a> and <a href="/docs/start">Again</a>.</p>
            </main>
        </body></html>"#;
        let base = Url::parse("https://diting.aginx.net/").unwrap();
        let md = super::parse_html_filtered(html, Some(&base), &[".ads".to_string()], true);
        assert!(!md.contains("Buy now"), "excluded subtree leaked: {md}");
        assert!(md.contains("[Start][1] and [Again][1]"), "{md}");
        assert!(
            md.contains("[1]: https://diting.aginx.net/docs/start"),
            "{md}"
        );
    }

    #[test]
    fn extract_tables_and_links_work_on_structured_html() {
        let html = r#"<html><body>
            <table>
              <caption>Benchmarks</caption>
              <thead><tr><th>Engine</th><th>RAM</th></tr></thead>
              <tbody>
                <tr><td>Diting</td><td>87 MB</td></tr>
                <tr><td>Chrome</td><td>520 MB</td></tr>
              </tbody>
            </table>
            <a href="/a#frag">A</a>
            <a href="/a">A dup</a>
            <a href="javascript:void(0)">JS</a>
            <a href="https://other.example/b">B</a>
        </body></html>"#;
        let tables = super::extract_tables_json(html);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].caption.as_deref(), Some("Benchmarks"));
        assert_eq!(tables[0].headers, vec!["Engine", "RAM"]);
        assert_eq!(
            tables[0].rows,
            vec![vec!["Diting", "87 MB"], vec!["Chrome", "520 MB"]]
        );

        let base = Url::parse("https://diting.aginx.net/home").unwrap();
        let links = super::extract_links(html, Some(&base));
        assert_eq!(
            links,
            vec!["https://diting.aginx.net/a", "https://other.example/b"]
        );
    }
}
