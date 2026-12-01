//! HTML → Markdown conversion on the htmlq / vendored html5ever 0.40 stack.
//!
//! Absorbs html2md's only used face (`parse_html`, four call sites in
//! render.rs / firecrawl_compat.rs) so the old html5ever 0.39 generation
//! leaves the dependency graph with it (#32). Output targets the same
//! construct shapes — ATX headings, `[text](url)` links, `![alt](src)`
//! images, `-`/`1.` lists with nesting, fenced code blocks with the
//! `language-*` class as the info string, `>` quotes, GFM pipe tables.
//!
//! Divergences from html2md, deliberate: headings are plain ATX (html2md
//! appended setext underlines and closing hashes), hard breaks are single
//! newlines (not two-space), and markdown metacharacters are NOT escaped —
//! this markdown is agent-facing output, and `\*` noise reads worse than a
//! literal asterisk. Whitespace collapses per HTML rules outside `pre`.

use crate::htmlq::Html;
use crate::htmlq::Node;
use ego_tree::NodeRef;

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
    let mut conv = Converter {
        strip_chrome,
        ..Converter::default()
    };
    for node in doc.tree.root().children() {
        conv.node(node);
    }
    clean(&conv.out)
}

/// Tags whose entire subtree produces no markdown.
const SKIP: [&str; 6] = ["script", "style", "noscript", "template", "head", "svg"];

/// Block-level tags: force a paragraph boundary before and after.
const BLOCK: [&str; 17] = [
    "p",
    "div",
    "section",
    "article",
    "header",
    "footer",
    "nav",
    "main",
    "aside",
    "figure",
    "figcaption",
    "form",
    "fieldset",
    "hr",
    "blockquote",
    "details",
    "summary",
];

#[derive(Default)]
struct Converter {
    out: String,
    /// Ordered-list counters, one per open `ol` nesting level.
    counters: Vec<u64>,
    /// When true, skip unambiguous page-chrome landmarks (`<nav>`, `<footer>`,
    /// `<aside>`, navigation/complementary ARIA roles, `.navbox`, etc.).
    strip_chrome: bool,
}

impl Converter {
    fn node(&mut self, node: NodeRef<'_, Node>) {
        match node.value() {
            Node::Text(text) => self.text(text),
            Node::Element(el) => self.element(el, node),
            _ => {}
        }
    }

    fn text(&mut self, text: &str) {
        let at_line_start = self.out.is_empty() || self.out.ends_with('\n');
        if text.trim().is_empty() {
            // A whitespace-only node between inline content is a word
            // separator (HTML collapses runs to one space) — keep exactly
            // one unless we're at a line boundary.
            if !at_line_start && !self.out.ends_with(' ') {
                self.out.push(' ');
            }
            return;
        }
        let collapsed = collapse(text);
        if at_line_start {
            self.push_inline(collapsed.trim_start_matches(' '));
        } else {
            self.push_inline(&collapsed);
        }
    }

    fn push_inline(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        // Space-join at the inline boundary without doubling.
        if !self.out.is_empty() && !self.out.ends_with(['\n', ' ']) && s.starts_with(' ') {
            self.out.push(' ');
            self.out.push_str(s.trim_start_matches(' '));
        } else if self.out.ends_with(' ') && s.starts_with(' ') {
            self.out.push_str(s.trim_start_matches(' '));
        } else {
            self.out.push_str(s);
        }
    }

    fn element(&mut self, el: &crate::htmlq::Element, node: NodeRef<'_, Node>) {
        let tag: &str = &el.name.local;
        if tag == "script" {
            if let Some(ty) = el.attr("type") {
                let lower = ty.to_ascii_lowercase();
                if lower.starts_with("math/tex") {
                    let mut tex = String::new();
                    for child in node.children() {
                        if let Node::Text(t) = child.value() {
                            tex.push_str(t);
                        }
                    }
                    let tex = tex.trim();
                    if !tex.is_empty() {
                        if lower.contains("mode=display") {
                            self.blank_line();
                            self.out.push_str(&format!("$${tex}$$\n\n"));
                        } else {
                            self.push_inline(&format!("${tex}$"));
                        }
                    }
                }
            }
            return;
        }
        if SKIP.contains(&tag)
            || is_math_visual_duplicate(el)
            || (self.strip_chrome && is_page_chrome(tag, el, node))
        {
            return;
        }
        match tag {
            "math" => {
                let tex = math_to_latex(node);
                let tex = tex.trim();
                if !tex.is_empty() {
                    let is_block = el
                        .attr("display")
                        .map(|d| d.eq_ignore_ascii_case("block"))
                        .unwrap_or(false);
                    if is_block {
                        self.blank_line();
                        self.out.push_str(&format!("$${tex}$$\n\n"));
                    } else {
                        self.push_inline(&format!("${tex}$"));
                    }
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = tag[1..].parse::<usize>().unwrap_or(1);
                self.blank_line();
                self.out.push_str(&"#".repeat(level));
                self.out.push(' ');
                self.children(node);
                self.out.push_str("\n\n");
            }
            "br" => self.out.push('\n'),
            "hr" => {
                self.blank_line();
                self.out.push_str("---\n\n");
            }
            "img" => {
                let alt = el.attr("alt").unwrap_or_default();
                let src = el.attr("src").unwrap_or_default();
                let title = el
                    .attr("title")
                    .map(|t| format!(" \"{t}\""))
                    .unwrap_or_default();
                if !src.is_empty() {
                    self.push_inline(&format!("![{alt}]({src}{title})"));
                }
            }
            "a" => {
                let href = el.attr("href").unwrap_or_default().to_string();
                let start = self.out.len();
                self.children(node);
                if !href.is_empty() && self.out.len() > start {
                    let label = self.out[start..].trim().to_string();
                    self.out.truncate(start);
                    if label.is_empty() {
                        self.push_inline(&href);
                    } else {
                        self.push_inline(&format!("[{label}]({href})"));
                    }
                }
            }
            "strong" | "b" => self.wrap_inline(node, "**"),
            "em" | "i" => self.wrap_inline(node, "*"),
            "del" | "s" | "strike" => self.wrap_inline(node, "~~"),
            "code" | "samp" | "kbd" => {
                let start = self.out.len();
                self.children(node);
                let code = self.out[start..].trim().to_string();
                self.out.truncate(start);
                if !code.is_empty() {
                    if tag == "code" && code.contains('\n') {
                        let lang = el.attr("class").map(class_lang).unwrap_or_default();
                        let fence = "`".repeat(max_backtick_run(&code).max(2) + 1);
                        self.blank_line();
                        self.out.push_str(&fence);
                        self.out.push_str(&lang);
                        self.out.push('\n');
                        self.out.push_str(&code);
                        self.out.push('\n');
                        self.out.push_str(&fence);
                        self.out.push_str("\n\n");
                    } else {
                        self.push_inline(&format!("`{code}`"));
                    }
                }
            }
            "pre" => {
                if is_gutter_or_chrome(el) {
                    return;
                }
                let (lang, content) = pre_content(node);
                let body = content.trim_matches('\n');
                if body.trim().is_empty() {
                    return;
                }
                let fence = "`".repeat(max_backtick_run(body).max(2) + 1);
                self.blank_line();
                self.out.push_str(&fence);
                self.out.push_str(&lang);
                self.out.push('\n');
                self.out.push_str(body);
                self.out.push('\n');
                self.out.push_str(&fence);
                self.out.push_str("\n\n");
            }
            "blockquote" => {
                // Legacy HTML docs (e.g. linuxdoc HOWTOs) indent `<pre>` via
                // `<blockquote><pre>...</pre></blockquote>`. Prefixing `> `
                // inside the fenced code block corrupts the code content;
                // unwrap pure-`<pre>` blockquotes directly.
                if is_pre_only_wrapper(node) {
                    self.children(node);
                    return;
                }
                self.blank_line();
                let start = self.out.len();
                self.children(node);
                let quoted = self.out[start..].to_string();
                self.out.truncate(start);
                for line in quoted.trim().lines() {
                    if line.trim().is_empty() {
                        self.out.push_str(">\n");
                    } else {
                        self.out.push_str("> ");
                        self.out.push_str(line);
                        self.out.push('\n');
                    }
                }
                self.out.push('\n');
            }
            "ul" => {
                self.blank_line();
                self.list_items(node, false, 0);
                self.out.push('\n');
            }
            "ol" => {
                self.blank_line();
                self.counters.push(0);
                self.list_items(node, true, 0);
                self.counters.pop();
                self.out.push('\n');
            }
            "table" => {
                // Layout tables (nested tables, `<pre>` code-highlight tables
                // with line-number gutters, or single-column headerless
                // wrappers) break if forced into GFM pipe syntax: unwrap them
                // as block content while skipping line-number gutter cells.
                if should_unwrap_table(node) {
                    self.unwrap_table(node, 0);
                    return;
                }
                let rendered = table(node);
                if !rendered.is_empty() {
                    self.blank_line();
                    self.out.push_str(&rendered);
                    self.out.push('\n');
                }
            }
            _ => {
                if BLOCK.contains(&tag) {
                    self.blank_line();
                }
                self.children(node);
                if BLOCK.contains(&tag) {
                    self.out.push('\n');
                    self.blank_line();
                }
            }
        }
    }

    fn children(&mut self, node: NodeRef<'_, Node>) {
        for child in node.children() {
            self.node(child);
        }
    }

    fn wrap_inline(&mut self, node: NodeRef<'_, Node>, marker: &str) {
        let start = self.out.len();
        self.children(node);
        let inner = self.out[start..].trim().to_string();
        self.out.truncate(start);
        if !inner.is_empty() {
            self.push_inline(&format!("{marker}{inner}{marker}"));
        }
    }

    fn list_items(&mut self, node: NodeRef<'_, Node>, ordered: bool, depth: usize) {
        let indent = "  ".repeat(depth);
        for li in node.children().filter(|c| is_tag(*c, "li")) {
            // The item body is everything except a nested list; the nested
            // list continues on the next line, indented one level deeper.
            let nested = li.children().find(|c| is_tag(*c, "ul") || is_tag(*c, "ol"));
            let marker = if ordered {
                let n = self
                    .counters
                    .last_mut()
                    .map(|c| {
                        *c += 1;
                        *c
                    })
                    .unwrap_or(1);
                format!("{n}. ")
            } else {
                "- ".to_string()
            };
            let start = self.out.len();
            self.out.push_str(&indent);
            self.out.push_str(&marker);
            for child in li.children() {
                if !(is_tag(child, "ul") || is_tag(child, "ol")) {
                    self.node(child);
                }
            }
            // Trim the trailing blank lines the item body may have emitted.
            let body = self.out[start..].trim_end().to_string();
            self.out.truncate(start);
            self.out.push_str(&body);
            self.out.push('\n');
            if let Some(sub) = nested {
                let sub_ordered = is_tag(sub, "ol");
                if sub_ordered {
                    self.counters.push(0);
                }
                self.list_items(sub, sub_ordered, depth + 1);
                if sub_ordered {
                    self.counters.pop();
                }
            }
        }
    }

    fn blank_line(&mut self) {
        while self.out.ends_with('\n') {
            self.out.pop();
        }
        if !self.out.is_empty() {
            self.out.push_str("\n\n");
        }
    }

    fn unwrap_table(&mut self, node: NodeRef<'_, Node>, depth: usize) {
        if depth > 12 {
            return;
        }
        for child in node.children() {
            let Some(el) = child.value().as_element() else {
                continue;
            };
            match &*el.name.local {
                "thead" | "tbody" | "tfoot" | "tr" => self.unwrap_table(child, depth + 1),
                "td" | "th" => {
                    if is_gutter_or_chrome(el) {
                        continue;
                    }
                    self.blank_line();
                    self.children(child);
                    self.out.push('\n');
                }
                "caption" => {
                    self.blank_line();
                    self.children(child);
                    self.out.push('\n');
                }
                _ => {}
            }
        }
    }
}

fn is_tag(node: NodeRef<'_, Node>, tag: &str) -> bool {
    node.value()
        .as_element()
        .map(|e| &*e.name.local == tag)
        .unwrap_or(false)
}

fn collapse(s: &str) -> String {
    // Collapse every whitespace run to one space, keeping one leading and
    // one trailing space as inline-boundary separators (the caller decides
    // whether a boundary is a line start, where they don't contribute).
    let mut out = String::with_capacity(s.len());
    let mut pending_ws = s.starts_with(|c: char| c.is_whitespace());
    for ch in s.chars() {
        if ch.is_whitespace() {
            pending_ws = true;
        } else {
            if pending_ws {
                out.push(' ');
            }
            pending_ws = false;
            out.push(ch);
        }
    }
    if s.ends_with(|c: char| c.is_whitespace()) {
        out.push(' ');
    }
    out
}

/// True for syntax-highlighter line-number gutters or copy-button UI chrome
/// that should not pollute fenced code blocks.
fn is_gutter_or_chrome(el: &crate::htmlq::Element) -> bool {
    if el.attr("aria-hidden") == Some("true") {
        // Only treat aria-hidden as gutter when paired with code/line-number cues.
        if let Some(cls) = el.attr("class") {
            let lower = cls.to_ascii_lowercase();
            if lower.contains("line") || lower.contains("gutter") || lower.contains("num") {
                return true;
            }
        }
    }
    let Some(cls) = el.attr("class") else {
        return false;
    };
    cls.split_whitespace().any(|tok| {
        let t = tok.to_ascii_lowercase();
        matches!(
            t.as_str(),
            "linenos"
                | "lineno"
                | "line-numbers"
                | "line-numbers-rows"
                | "gutter"
                | "hljs-ln-numbers"
                | "blob-num"
                | "code-copy"
                | "copy-code"
                | "copy-button"
        )
    })
}

/// True when `node` wraps only `<pre>` element(s) (plus whitespace text).
fn is_pre_only_wrapper(node: NodeRef<'_, Node>) -> bool {
    let mut saw_pre = false;
    for child in node.children() {
        match child.value() {
            Node::Text(t) if t.trim().is_empty() => {}
            Node::Element(el) if &*el.name.local == "pre" => saw_pre = true,
            _ => return false,
        }
    }
    saw_pre
}

/// Longest consecutive backtick run in `s` (for dynamic fence sizing).
fn max_backtick_run(s: &str) -> usize {
    let mut best = 0usize;
    let mut cur = 0usize;
    for b in s.bytes() {
        if b == b'`' {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

/// Extract `(language, raw-text)` from a `pre` element: the language comes
/// from the pre's own or its `code` child's `language-*`/`lang-*`/`lang` attr,
/// the text from text descendants with original whitespace.
fn pre_content(node: NodeRef<'_, Node>) -> (String, String) {
    let mut lang = String::new();
    let mut content = String::new();
    if let Some(el) = node.value().as_element() {
        if let Some(class) = el.attr("class") {
            lang = class_lang(class);
        }
        if lang.is_empty() {
            if let Some(l) = el.attr("lang") {
                lang = l.trim().to_string();
            }
        }
    }
    for child in node.children() {
        match child.value() {
            Node::Text(t) => content.push_str(t),
            Node::Element(el) => {
                if SKIP.contains(&&*el.name.local)
                    || &*el.name.local == "button"
                    || is_gutter_or_chrome(el)
                {
                    continue;
                }
                if lang.is_empty() {
                    if let Some(class) = el.attr("class") {
                        lang = class_lang(class);
                    }
                    if lang.is_empty() {
                        if let Some(l) = el.attr("lang") {
                            lang = l.trim().to_string();
                        }
                    }
                }
                collect_text(child, &mut content);
            }
            _ => {}
        }
    }
    (lang, content)
}

fn collect_text(node: NodeRef<'_, Node>, out: &mut String) {
    match node.value() {
        Node::Text(t) => out.push_str(t),
        Node::Element(el) => {
            let tag = el.name.local.as_ref();
            if SKIP.contains(&tag) || tag == "button" || is_gutter_or_chrome(el) {
                return;
            }
            if tag == "br" {
                out.push('\n');
                return;
            }
            let is_line_block = matches!(tag, "div" | "p" | "li" | "tr");
            if is_line_block && !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            for child in node.children() {
                collect_text(child, out);
            }
            if is_line_block && !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
        }
        _ => {}
    }
}

fn class_lang(classes: &str) -> String {
    classes
        .split_whitespace()
        .find_map(|c| {
            c.strip_prefix("language-")
                .or_else(|| c.strip_prefix("lang-"))
                .or_else(|| c.strip_prefix("brush:"))
        })
        .unwrap_or_default()
        .trim_end_matches(';')
        .to_string()
}

/// Decide whether a `<table>` is a layout/code wrapper rather than a data table:
/// - Explicit ARIA `role="presentation"` / `role="none"`
/// - Contains a `<pre>` block (Pygments/SyntaxHighlighter code tables)
/// - Contains a nested `<table>` inside a cell (legacy HTML4 page layouts)
/// - Has at most 1 column across every row and no `<th>` headers
/// - Has zero non-empty text cells
fn should_unwrap_table(node: NodeRef<'_, Node>) -> bool {
    if let Some(el) = node.value().as_element() {
        if let Some(role) = el.attr("role") {
            if role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none") {
                return true;
            }
        }
    }
    let mut has_th = false;
    let mut max_cols = 0usize;
    let mut row_count = 0usize;
    let mut has_non_empty_cell = false;
    let mut stack = vec![(node, 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > 12 {
            continue;
        }
        for child in cur.children() {
            let Some(el) = child.value().as_element() else {
                continue;
            };
            match &*el.name.local {
                "thead" | "tbody" | "tfoot" => stack.push((child, depth + 1)),
                "tr" => {
                    let mut cols = 0usize;
                    for cell in child.children() {
                        let Some(cel) = cell.value().as_element() else {
                            continue;
                        };
                        let ctag = &*cel.name.local;
                        if ctag == "th" {
                            has_th = true;
                        }
                        if ctag == "td" || ctag == "th" {
                            if subtree_has_any_tag(cell, &["pre", "table"], 0) {
                                return true;
                            }
                            if !has_non_empty_cell && subtree_has_text(cell, 0) {
                                has_non_empty_cell = true;
                            }
                            cols += cell_colspan(cel);
                        }
                    }
                    if cols > 0 {
                        row_count += 1;
                        max_cols = max_cols.max(cols);
                    }
                }
                _ => {}
            }
        }
    }
    if row_count == 0 || !has_non_empty_cell {
        return true;
    }
    !has_th && max_cols <= 1
}

/// Unambiguous non-content page chrome skipped by [`parse_main_html`].
fn is_page_chrome(tag: &str, el: &crate::htmlq::Element, node: NodeRef<'_, Node>) -> bool {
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

fn subtree_has_any_tag(node: NodeRef<'_, Node>, targets: &[&str], depth: usize) -> bool {
    if depth > 16 {
        return false;
    }
    for child in node.children() {
        if let Some(el) = child.value().as_element() {
            let tag = &*el.name.local;
            if targets.contains(&tag) {
                return true;
            }
            if !SKIP.contains(&tag) && subtree_has_any_tag(child, targets, depth + 1) {
                return true;
            }
        }
    }
    false
}

fn subtree_has_text(node: NodeRef<'_, Node>, depth: usize) -> bool {
    if depth > 16 {
        return false;
    }
    for child in node.children() {
        match child.value() {
            Node::Text(t) if !t.trim().is_empty() => return true,
            Node::Element(el) => {
                let tag = &*el.name.local;
                if !SKIP.contains(&tag) && subtree_has_text(child, depth + 1) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Visual rendering duplicates emitted alongside `<math>` by KaTeX / MathJax.
fn is_math_visual_duplicate(el: &crate::htmlq::Element) -> bool {
    let Some(cls) = el.attr("class") else {
        return false;
    };
    cls.split_whitespace().any(|tok| {
        matches!(
            tok,
            "katex-html" | "MathJax_Preview" | "mjx-chtml" | "MJX_LiveRegion"
        )
    })
}

/// Convert a `<math>` element to LaTeX: prefer an embedded TeX `<annotation>`,
/// otherwise walk the MathML presentation tree.
fn math_to_latex(node: NodeRef<'_, Node>) -> String {
    if let Some(tex) = find_tex_annotation(node, 0) {
        return tex;
    }
    let mut out = String::new();
    mathml_node(node, &mut out, 0);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn find_tex_annotation(node: NodeRef<'_, Node>, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    for child in node.children() {
        if let Some(el) = child.value().as_element() {
            if &*el.name.local == "annotation" {
                let enc = el.attr("encoding").unwrap_or_default().to_ascii_lowercase();
                if enc.contains("tex") || enc.contains("latex") {
                    let mut text = String::new();
                    collect_raw_text(child, &mut text);
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
            if let Some(found) = find_tex_annotation(child, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

fn collect_raw_text(node: NodeRef<'_, Node>, out: &mut String) {
    match node.value() {
        Node::Text(t) => out.push_str(t),
        Node::Element(_) => {
            for child in node.children() {
                collect_raw_text(child, out);
            }
        }
        _ => {}
    }
}

fn mathml_element_children(node: NodeRef<'_, Node>) -> Vec<NodeRef<'_, Node>> {
    node.children()
        .filter(|c| matches!(c.value(), Node::Element(_)))
        .collect()
}

fn mathml_render_child(node: NodeRef<'_, Node>, depth: usize) -> String {
    let mut s = String::new();
    mathml_node(node, &mut s, depth + 1);
    s.trim().to_string()
}

fn mathml_node(node: NodeRef<'_, Node>, out: &mut String, depth: usize) {
    if depth > 32 {
        return;
    }
    match node.value() {
        Node::Text(t) => {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                out.push_str(trimmed);
            }
        }
        Node::Element(el) => {
            let tag = &*el.name.local;
            match tag {
                "annotation" | "annotation-xml" | "mphantom" => {}
                "mspace" => out.push(' '),
                "mtext" => {
                    let mut t = String::new();
                    collect_raw_text(node, &mut t);
                    let trimmed = t.trim();
                    if !trimmed.is_empty() {
                        out.push_str("\\text{");
                        out.push_str(trimmed);
                        out.push('}');
                    }
                }
                "mi" | "mn" | "mo" | "ms" => {
                    let mut t = String::new();
                    collect_raw_text(node, &mut t);
                    let trimmed = t.trim();
                    if !trimmed.is_empty() {
                        out.push_str(trimmed);
                    }
                }
                "mfrac" => {
                    let ch = mathml_element_children(node);
                    if ch.len() >= 2 {
                        let num = mathml_render_child(ch[0], depth);
                        let den = mathml_render_child(ch[1], depth);
                        out.push_str(&format!("\\frac{{{num}}}{{{den}}}"));
                    } else {
                        for c in ch {
                            mathml_node(c, out, depth + 1);
                        }
                    }
                }
                "msup" => {
                    let ch = mathml_element_children(node);
                    if ch.len() >= 2 {
                        let base = mathml_render_child(ch[0], depth);
                        let sup = mathml_render_child(ch[1], depth);
                        out.push_str(&format!("{{{base}}}^{{{sup}}}"));
                    } else {
                        for c in ch {
                            mathml_node(c, out, depth + 1);
                        }
                    }
                }
                "msub" => {
                    let ch = mathml_element_children(node);
                    if ch.len() >= 2 {
                        let base = mathml_render_child(ch[0], depth);
                        let sub = mathml_render_child(ch[1], depth);
                        out.push_str(&format!("{{{base}}}_{{{sub}}}"));
                    } else {
                        for c in ch {
                            mathml_node(c, out, depth + 1);
                        }
                    }
                }
                "msubsup" | "munderover" => {
                    let ch = mathml_element_children(node);
                    if ch.len() >= 3 {
                        let base = mathml_render_child(ch[0], depth);
                        let sub = mathml_render_child(ch[1], depth);
                        let sup = mathml_render_child(ch[2], depth);
                        out.push_str(&format!("{{{base}}}_{{{sub}}}^{{{sup}}}"));
                    } else {
                        for c in ch {
                            mathml_node(c, out, depth + 1);
                        }
                    }
                }
                "msqrt" => {
                    let mut inner = String::new();
                    for c in node.children() {
                        mathml_node(c, &mut inner, depth + 1);
                    }
                    out.push_str(&format!("\\sqrt{{{}}}", inner.trim()));
                }
                "mroot" => {
                    let ch = mathml_element_children(node);
                    if ch.len() >= 2 {
                        let base = mathml_render_child(ch[0], depth);
                        let idx = mathml_render_child(ch[1], depth);
                        out.push_str(&format!("\\sqrt[{idx}]{{{base}}}"));
                    } else {
                        for c in ch {
                            mathml_node(c, out, depth + 1);
                        }
                    }
                }
                "mover" => {
                    let ch = mathml_element_children(node);
                    if ch.len() >= 2 {
                        let base = mathml_render_child(ch[0], depth);
                        let over = mathml_render_child(ch[1], depth);
                        match over.as_str() {
                            "¯" | "‾" | "−" | "-" | "_" => {
                                out.push_str(&format!("\\overline{{{base}}}"))
                            }
                            "^" | "ˆ" => out.push_str(&format!("\\hat{{{base}}}")),
                            "~" | "˜" => out.push_str(&format!("\\tilde{{{base}}}")),
                            "→" => out.push_str(&format!("\\vec{{{base}}}")),
                            "." | "˙" => out.push_str(&format!("\\dot{{{base}}}")),
                            _ => out.push_str(&format!("\\overset{{{over}}}{{{base}}}")),
                        }
                    } else {
                        for c in ch {
                            mathml_node(c, out, depth + 1);
                        }
                    }
                }
                "munder" => {
                    let ch = mathml_element_children(node);
                    if ch.len() >= 2 {
                        let base = mathml_render_child(ch[0], depth);
                        let under = mathml_render_child(ch[1], depth);
                        if matches!(under.as_str(), "_" | "‾" | "¯") {
                            out.push_str(&format!("\\underline{{{base}}}"));
                        } else {
                            out.push_str(&format!("\\underset{{{under}}}{{{base}}}"));
                        }
                    } else {
                        for c in ch {
                            mathml_node(c, out, depth + 1);
                        }
                    }
                }
                "mfenced" => {
                    let open = el.attr("open").unwrap_or("(");
                    let close = el.attr("close").unwrap_or(")");
                    let sep = el.attr("separators").unwrap_or(",");
                    let ch = mathml_element_children(node);
                    out.push_str(open);
                    for (i, c) in ch.iter().enumerate() {
                        if i > 0 {
                            out.push_str(sep);
                        }
                        mathml_node(*c, out, depth + 1);
                    }
                    out.push_str(close);
                }
                "mtable" => {
                    let rows: Vec<String> = mathml_element_children(node)
                        .into_iter()
                        .filter(|r| is_tag(*r, "mtr") || is_tag(*r, "mlabeledtr"))
                        .map(|r| {
                            mathml_element_children(r)
                                .into_iter()
                                .filter(|c| is_tag(*c, "mtd"))
                                .map(|c| mathml_render_child(c, depth))
                                .collect::<Vec<_>>()
                                .join(" & ")
                        })
                        .collect();
                    if !rows.is_empty() {
                        out.push_str("\\begin{matrix}");
                        out.push_str(&rows.join(" \\\\ "));
                        out.push_str("\\end{matrix}");
                    }
                }
                _ => {
                    for c in node.children() {
                        mathml_node(c, out, depth + 1);
                    }
                }
            }
        }
        _ => {}
    }
}

fn cell_colspan(el: &crate::htmlq::Element) -> usize {
    el.attr("colspan")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(1)
        .min(16)
}

/// Render a `table` as a GFM pipe table. A table without rows yields "".
fn table(node: NodeRef<'_, Node>) -> String {
    let rows = table_rows(node, 0);
    let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if rows.is_empty() || max_cols == 0 {
        return String::new();
    }
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        out.push('|');
        for col in 0..max_cols {
            let cell = row.get(col).map(String::as_str).unwrap_or("");
            out.push(' ');
            out.push_str(cell);
            out.push_str(" |");
        }
        out.push('\n');
        if i == 0 {
            out.push('|');
            for _ in 0..max_cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out
}

fn table_rows(node: NodeRef<'_, Node>, depth: usize) -> Vec<Vec<String>> {
    if depth > 12 {
        return Vec::new();
    }
    let mut rows = Vec::new();
    for child in node.children() {
        if !matches!(child.value(), Node::Element(_)) {
            continue;
        }
        match tag_name(child) {
            Some("tr") => {
                let mut cells = Vec::new();
                for c in child.children() {
                    if let Some(el) = c.value().as_element() {
                        if matches!(&*el.name.local, "td" | "th") {
                            let span = cell_colspan(el);
                            cells.push(cell_text(c));
                            for _ in 1..span {
                                cells.push(String::new());
                            }
                        }
                    }
                }
                if !cells.is_empty() {
                    rows.push(cells);
                }
            }
            Some("thead" | "tbody" | "tfoot") => rows.extend(table_rows(child, depth + 1)),
            _ => {}
        }
    }
    rows
}

fn tag_name(node: NodeRef<'_, Node>) -> Option<&str> {
    node.value().as_element().map(|e| &*e.name.local)
}

/// A cell is its inline content flattened to a single line (newlines collapsed
/// to spaces so a `<br>`/`<p>` inside `<td>`/`<th>` never shatters the GFM
/// pipe row; `|` escaped so it can't shift columns).
fn cell_text(node: NodeRef<'_, Node>) -> String {
    let mut conv = Converter::default();
    for child in node.children() {
        conv.node(child);
    }
    conv.out
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|")
}

fn clean(data: &str) -> String {
    let mut out = String::with_capacity(data.len());
    let mut blank = 0;
    for line in data.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
        } else {
            blank = 0;
        }
        if blank <= 1 {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim().to_string() + "\n"
}

#[cfg(test)]
mod tests {
    use super::parse_html;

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
    fn quotes_prefix_each_line() {
        let md = parse_html("<blockquote><p>line one</p><p>line two</p></blockquote>");
        assert_eq!(md, "> line one\n>\n> line two\n");
    }

    #[test]
    fn tables_become_gfm_pipes() {
        let md = parse_html(
            "<table><tr><th>k</th><th>v</th></tr><tr><td>a|b</td><td>1</td></tr></table>",
        );
        assert_eq!(md, "| k | v |\n| --- | --- |\n| a\\|b | 1 |\n");
    }

    #[test]
    fn whitespace_collapses_but_pre_keeps_it() {
        let md = parse_html("<p>hello\n\n   world\t!</p><pre>  keep\n   me  </pre>");
        assert_eq!(md, "hello world !\n\n```\n  keep\n   me\n```\n");
    }

    #[test]
    fn skipped_tags_vanish() {
        let md = parse_html("<div><script>evil()</script><style>a{}</style><p>kept</p></div>");
        assert_eq!(md, "kept\n");
    }

    #[test]
    fn hr_and_br_shapes() {
        let md = parse_html("<p>a<br>b</p><hr><p>c</p>");
        assert_eq!(md, "a\nb\n\n---\n\nc\n");
    }

    #[test]
    fn real_page_shape_end_to_end() {
        // Representative stripped-body shape: header + nav chaff around the
        // article is the common firecrawl/render_markdown input.
        let md = parse_html(
            r#"<html><body>
               <nav><a href="/">home</a> <a href="/about">about</a></nav>
               <article><h1>Engines</h1>
               <p>Diting renders <em>fast</em>. See <a href="https://diting.test">docs</a>.</p>
               <h2>Stack</h2><ul><li>taffy</li><li>swash</li></ul>
               <pre><code class="language-js">let x = 1;</code></pre>
               </article></body></html>"#,
        );
        let want = "\
[home](/) [about](/about)

# Engines

Diting renders *fast*. See [docs](https://diting.test).

## Stack

- taffy
- swash

```js
let x = 1;
```
";
        assert_eq!(md, want);
    }

    #[test]
    fn multiline_table_cells_and_colspan_stay_valid_gfm() {
        let md = parse_html(
            "<table><tr><th>Name<br>(unit)</th><th colspan=\"2\">Values</th></tr>\
             <tr><td><p>Row 1</p><p>sub</p></td><td>10</td><td>20</td></tr></table>",
        );
        assert_eq!(
            md,
            "| Name (unit) | Values |  |\n| --- | --- | --- |\n| Row 1 sub | 10 | 20 |\n"
        );
    }

    #[test]
    fn code_table_with_linenos_unwraps_cleanly() {
        let md = parse_html(
            "<table class=\"highlighttable\"><tr>\
             <td class=\"linenos\"><pre>1\n2</pre></td>\
             <td class=\"code\"><pre><code class=\"language-py\">def f():\n    return 1\n</code></pre></td>\
             </tr></table>",
        );
        assert_eq!(md, "```py\ndef f():\n    return 1\n```\n");
    }

    #[test]
    fn blockquote_wrapping_pre_and_backtick_fences_preserved() {
        let md = parse_html("<blockquote><pre>```js\nconst x = 1;\n```</pre></blockquote>");
        assert_eq!(md, "````\n```js\nconst x = 1;\n```\n````\n");
    }

    #[test]
    fn mathml_and_katex_annotation_convert_to_latex() {
        let md = parse_html(
            "<p>Ratio <math><msub><mi>R</mi><mn>1</mn></msub><mo>=</mo>\
             <mfrac><mi>a</mi><mi>b</mi></mfrac></math> and \
             <span class=\"katex\"><span class=\"katex-mathml\"><math><semantics>\
             <mrow><mn>1</mn></mrow><annotation encoding=\"application/x-tex\">1/72</annotation>\
             </semantics></math></span><span class=\"katex-html\">1/72</span></span>.</p>",
        );
        assert_eq!(md, "Ratio ${R}_{1}=\\frac{a}{b}$ and $1/72$.\n");
    }

    #[test]
    fn multiline_code_without_pre_becomes_fenced_block() {
        let md = parse_html("<p>Example:</p><code>var a = 1;<br>var b = 2;</code>");
        assert_eq!(md, "Example:\n\n```\nvar a = 1;\nvar b = 2;\n```\n");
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
        let main = super::parse_main_html(&format!(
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
}
