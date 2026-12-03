//! HTML → Markdown adapter over `htmlq` backed by [`diting_html2md`].
//!
//! Replaces the ad-hoc converter with a thin `diting_html2md::Dom` adapter
//! over `crate::htmlq::Html`, keeping `parse_html` and `parse_main_html`
//! (chrome-pruned Tier 1 extraction with 200-char / 20% fallback) intact.

use crate::htmlq::{Element, Html, Node};
use diting_html2md::{Converter, Dom, NodeKind, Options};
use ego_tree::{NodeId, NodeRef};

/// Convert an HTML document (or fragment) to markdown.
pub fn parse_html(html: &str) -> String {
    parse_html_with_mode(html, false)
}

/// Convert an HTML document to markdown while pruning unambiguous page chrome
/// (`<nav>`, `<footer>`, `<aside>`, navigation/complementary ARIA landmarks,
/// Wikipedia `.navbox`/`.mw-editsection`, cookie banners). Falls back to
/// [`parse_html`] when pruning would leave fewer than 200 chars or less than
/// 20% of the full document text so small or unconventional pages never lose
/// their content.
pub fn parse_main_html(html: &str) -> String {
    let pruned = parse_html_with_mode(html, true);
    let pruned_len = pruned.trim().chars().count();
    if pruned_len >= 200 {
        let full = parse_html_with_mode(html, false);
        let full_len = full.trim().chars().count();
        if full_len == 0 || pruned_len * 5 >= full_len {
            return pruned;
        }
        return full;
    }
    parse_html_with_mode(html, false)
}

fn parse_html_with_mode(html: &str, strip_chrome: bool) -> String {
    let doc = Html::parse_document(html);
    let dom = HtmlqDom {
        doc: &doc,
        strip_chrome,
    };
    let root = doc.tree.root().id();
    let out = Converter::new(Options::default()).convert(&dom, root);
    if out.is_empty() {
        String::new()
    } else {
        out + "\n"
    }
}

struct HtmlqDom<'a> {
    doc: &'a Html,
    strip_chrome: bool,
}

impl<'a> HtmlqDom<'a> {
    fn is_skipped(&self, node: NodeRef<'a, Node>) -> bool {
        if !self.strip_chrome {
            return false;
        }
        if let Node::Element(el) = node.value() {
            return is_page_chrome(&el.name.local, el, node);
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
        let node = self.doc.tree.get(id)?;
        node.value().as_element()?.attr(name)
    }
}

/// Unambiguous non-content page chrome skipped by [`parse_main_html`].
fn is_page_chrome(tag: &str, el: &Element, node: NodeRef<'_, Node>) -> bool {
    if matches!(tag, "nav" | "footer" | "aside") {
        return true;
    }
    if tag == "header" && !has_ancestor_tag(node, &["article", "main"]) {
        return true;
    }
    if let Some(role) = el.attr("role") {
        if role.eq_ignore_ascii_case("navigation")
            || role.eq_ignore_ascii_case("banner")
            || role.eq_ignore_ascii_case("contentinfo")
            || role.eq_ignore_ascii_case("complementary")
            || role.eq_ignore_ascii_case("search")
        {
            return true;
        }
    }
    if let Some(id) = el.attr("id") {
        let lower = id.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "sidebar"
                | "left-sidebar"
                | "right-sidebar"
                | "footer"
                | "site-footer"
                | "site-header"
                | "site-navigation"
                | "navbar"
                | "comments"
                | "respond"
                | "toc"
                | "mw-navigation"
                | "mw-panel"
                | "mw-head"
                | "catlinks"
        ) {
            return true;
        }
    }
    if let Some(cls) = el.attr("class") {
        if cls.split_whitespace().any(|tok| {
            let t = tok.to_ascii_lowercase();
            matches!(
                t.as_str(),
                "navbox"
                    | "mw-editsection"
                    | "noprint"
                    | "cookie-banner"
                    | "cookie-notice"
                    | "cookie-consent"
                    | "breadcrumb"
                    | "breadcrumbs"
                    | "sidebar"
                    | "site-header"
                    | "site-footer"
                    | "site-nav"
                    | "navbar"
                    | "comments"
                    | "comment-list"
                    | "related-posts"
                    | "social-share"
                    | "share-buttons"
            )
        }) {
            return true;
        }
    }
    false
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
    use super::{parse_html, parse_main_html};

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
}
