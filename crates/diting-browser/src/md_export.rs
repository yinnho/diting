//! Unified Rendered-DOM → Markdown converter for the browser `/fetch` pipeline.
//!
//! Consumes `ExportedDom` (flattened Shadow DOM + `<slot>` projection +
//! inlined `<iframe>` containers marked with `data-diting-frame-url`) and
//! converts the live DOM structure directly to Markdown without flattening
//! through `innerText` or regex-splicing links/tables back in:
//! - Resolves relative `href`/`src` against the active document/frame base URL.
//! - Preserves ATX headings (`h1`–`h6`), stripping same-page `#fragment`
//!   self-links inside headings so section boundaries stay clean.
//! - Handles both semantic HTML `<table>` and ARIA `role="table"` / `role="grid"`
//!   (including `aria-colindex` alignment) while keeping `[label](url)` links
//!   inside cells.
//! - Preserves `<button>` block boundaries (preventing `Load More` controls
//!   from gluing onto preceding cards/reviews) and multi-block `<a href>` card
//!   separators (`<br>`).
//! - Preserves fenced `<pre><code>` blocks and MathML / KaTeX LaTeX formulas.

use crate::htmlq::{Html, Node, Selector};
use diting::diting_browser::ExportedDom;
use ego_tree::NodeRef;
use url::Url;

#[derive(Debug, Clone, Default)]
pub struct MdConvertOptions<'a> {
    pub base_url: Option<&'a str>,
    pub selector: Option<&'a str>,
}

/// Convert an `ExportedDom` snapshot into clean, structure-preserving Markdown.
pub fn convert_exported_dom(exported: &ExportedDom, opts: &MdConvertOptions<'_>) -> String {
    let base_str = opts
        .base_url
        .filter(|s| !s.is_empty())
        .unwrap_or(exported.base_url.as_str());
    let base_url = Url::parse(base_str).ok();
    let doc = Html::parse_document(&exported.html);
    let mut conv = DomMdConverter::new(base_url);

    if let Some(sel_str) = opts.selector.filter(|s| !s.trim().is_empty()) {
        if let Ok(selector) = Selector::parse(sel_str) {
            let mut matched = false;
            for el in doc.select(&selector) {
                matched = true;
                conv.node(*el);
                conv.ensure_blank_line();
            }
            if matched {
                return clean_md(&conv.out);
            }
        }
    }

    for child in doc.tree.root().children() {
        conv.node(child);
    }
    clean_md(&conv.out)
}

const SKIP_TAGS: [&str; 6] = ["script", "style", "noscript", "template", "head", "svg"];

const BLOCK_TAGS: [&str; 19] = [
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
    "button",
    "dl",
];

struct DomMdConverter {
    out: String,
    base_stack: Vec<Url>,
    list_counters: Vec<Option<u64>>,
    in_pre: bool,
    in_cell: bool,
}

impl DomMdConverter {
    fn new(base: Option<Url>) -> Self {
        let mut base_stack = Vec::new();
        if let Some(u) = base {
            base_stack.push(u);
        }
        Self {
            out: String::new(),
            base_stack,
            list_counters: Vec::new(),
            in_pre: false,
            in_cell: false,
        }
    }

    fn current_base(&self) -> Option<&Url> {
        self.base_stack.last()
    }

    fn resolve_url(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("javascript:")
            || trimmed.starts_with("data:")
            || trimmed.starts_with("vbscript:")
        {
            return None;
        }
        if let Some(base) = self.current_base() {
            if let Ok(abs) = base.join(trimmed) {
                return Some(abs.into());
            }
        }
        Some(trimmed.to_string())
    }

    fn is_same_page_fragment(&self, raw_href: &str, resolved: &str) -> bool {
        let t = raw_href.trim();
        if t.starts_with('#') {
            return true;
        }
        if !resolved.contains('#') {
            return false;
        }
        let Some(base) = self.current_base() else {
            return false;
        };
        let base_no_frag = base.as_str().split('#').next().unwrap_or("");
        let res_no_frag = resolved.split('#').next().unwrap_or("");
        !base_no_frag.is_empty() && base_no_frag == res_no_frag
    }

    fn ensure_newline(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn ensure_blank_line(&mut self) {
        if self.out.is_empty() {
            return;
        }
        if self.out.ends_with("\n\n") {
            return;
        }
        if self.out.ends_with('\n') {
            self.out.push('\n');
        } else {
            self.out.push_str("\n\n");
        }
    }

    fn node(&mut self, node: NodeRef<'_, Node>) {
        match node.value() {
            Node::Text(t) => {
                if self.in_pre {
                    self.out.push_str(&t.text);
                } else {
                    self.push_collapsed_text(&t.text);
                }
            }
            Node::Element(el) => {
                let tag = el.name().to_ascii_lowercase();
                if SKIP_TAGS.contains(&tag.as_str()) {
                    return;
                }
                if el.attr("aria-hidden") == Some("true") {
                    return;
                }
                // KaTeX duplicates formulas in `.katex-html` alongside `.katex-mathml`.
                if has_class(el, "katex-html") {
                    return;
                }
                // Inside table cells, skip hidden / visually-hidden sort-control
                // labels (MUI, HeroUI, Syncfusion, RSuite) so cells stay clean.
                // Outside tables, keep `.sr-only` headings & collapsed tabs intact.
                if self.in_cell && is_hidden_in_cell(el) {
                    return;
                }

                // Frame wrapper emitted by `DomTree::export_html`: push child base URL.
                let pushed_frame_base = el
                    .attr("data-diting-frame-url")
                    .and_then(|u| Url::parse(u).ok())
                    .map(|u| {
                        self.base_stack.push(u);
                    })
                    .is_some();

                match tag.as_str() {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        let level = tag.as_bytes()[1].saturating_sub(b'0') as usize;
                        self.emit_heading(node, level);
                    }
                    "a" => self.emit_link(node, el, false),
                    "img" => self.emit_image(el),
                    "br" => self.out.push('\n'),
                    "hr" => {
                        self.ensure_blank_line();
                        self.out.push_str("---\n\n");
                    }
                    "pre" => self.emit_pre(node),
                    "code" if !self.in_pre => self.emit_inline_code(node),
                    "math" => self.emit_math(node),
                    "ul" => {
                        self.ensure_newline();
                        self.list_counters.push(None);
                        for c in node.children() {
                            self.node(c);
                        }
                        self.list_counters.pop();
                        self.ensure_newline();
                    }
                    "ol" => {
                        self.ensure_newline();
                        let start = el
                            .attr("start")
                            .and_then(|s| s.trim().parse::<u64>().ok())
                            .unwrap_or(1);
                        self.list_counters.push(Some(start));
                        for c in node.children() {
                            self.node(c);
                        }
                        self.list_counters.pop();
                        self.ensure_newline();
                    }
                    "li" => self.emit_list_item(node),
                    "blockquote" => {
                        self.ensure_blank_line();
                        let inner = self.render_subtree(node);
                        for line in inner.lines() {
                            self.out.push_str("> ");
                            self.out.push_str(line);
                            self.out.push('\n');
                        }
                        self.ensure_blank_line();
                    }
                    "table" => self.emit_table(node),
                    _ if is_aria_table(el) => self.emit_table(node),
                    "dt" => {
                        self.ensure_newline();
                        for c in node.children() {
                            self.node(c);
                        }
                        self.ensure_newline();
                    }
                    "dd" => {
                        self.ensure_newline();
                        for c in node.children() {
                            self.node(c);
                        }
                        self.ensure_newline();
                    }
                    _ => {
                        let is_block = BLOCK_TAGS.contains(&tag.as_str());
                        if is_block {
                            self.ensure_newline();
                        }
                        for c in node.children() {
                            self.node(c);
                        }
                        if is_block {
                            self.ensure_newline();
                        }
                    }
                }

                if pushed_frame_base {
                    self.base_stack.pop();
                }
            }
            Node::Document | Node::Fragment => {
                for c in node.children() {
                    self.node(c);
                }
            }
            _ => {}
        }
    }

    fn push_collapsed_text(&mut self, text: &str) {
        let mut prev_ws =
            self.out.is_empty() || self.out.chars().last().is_some_and(|c| c.is_whitespace());
        for ch in text.chars() {
            if ch.is_whitespace() {
                if !prev_ws {
                    self.out.push(' ');
                    prev_ws = true;
                }
            } else {
                self.out.push(ch);
                prev_ws = false;
            }
        }
    }

    fn emit_heading(&mut self, node: NodeRef<'_, Node>, level: usize) {
        let mut sub = DomMdConverter::new(self.current_base().cloned());
        sub.emit_heading_children(node);
        let text = collapse_ws(&sub.out);
        if text.is_empty() {
            return;
        }
        self.ensure_blank_line();
        for _ in 0..level.clamp(1, 6) {
            self.out.push('#');
        }
        self.out.push(' ');
        self.out.push_str(&text);
        self.out.push_str("\n\n");
    }

    fn emit_heading_children(&mut self, node: NodeRef<'_, Node>) {
        for c in node.children() {
            match c.value() {
                Node::Element(el) if el.name().eq_ignore_ascii_case("a") => {
                    self.emit_link(c, el, true);
                }
                _ => self.node(c),
            }
        }
    }

    fn emit_link(&mut self, node: NodeRef<'_, Node>, el: &crate::htmlq::Element, in_heading: bool) {
        let raw_href = el.attr("href").unwrap_or("");
        let resolved = self.resolve_url(raw_href);

        // Same-page #fragment self-links inside headings stay plain heading text.
        if in_heading {
            if let Some(ref abs) = resolved {
                if self.is_same_page_fragment(raw_href, abs) {
                    let plain = collapse_ws(&self.collect_plain_text(node));
                    if !plain.is_empty() && !is_symbol_only(&plain) {
                        self.push_collapsed_text(&plain);
                    }
                    return;
                }
            }
        }

        let Some(href) = resolved else {
            for c in node.children() {
                self.node(c);
            }
            return;
        };

        // Check if this link is a multi-block card (e.g. <a href><h3>Title</h3><p>Desc</p></a>).
        let block_parts = self.collect_card_block_parts(node);
        let label = if block_parts.len() >= 2 {
            block_parts.join("<br>")
        } else {
            collapse_ws(&self.collect_plain_text(node))
        };

        if label.is_empty() || is_symbol_only(&label) {
            return;
        }
        if !self.out.is_empty()
            && !self
                .out
                .chars()
                .last()
                .is_some_and(|c| c.is_whitespace() || c == '(' || c == '[')
        {
            self.out.push(' ');
        }
        self.out.push('[');
        self.out.push_str(&escape_md_label(&label));
        self.out.push_str("](");
        self.out.push_str(&escape_md_url(&href));
        self.out.push(')');
    }

    fn collect_card_block_parts(&self, link_node: NodeRef<'_, Node>) -> Vec<String> {
        let mut parts = Vec::new();
        for c in link_node.children() {
            if let Node::Element(el) = c.value() {
                let t = el.name().to_ascii_lowercase();
                if matches!(
                    t.as_str(),
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "div" | "section" | "article"
                ) {
                    let sub_parts = self.collect_card_block_parts(c);
                    if sub_parts.len() >= 2 {
                        parts.extend(sub_parts);
                    } else {
                        let txt = collapse_ws(&self.collect_plain_text(c));
                        if !txt.is_empty() {
                            parts.push(txt);
                        }
                    }
                }
            }
        }
        parts
    }

    fn emit_image(&mut self, el: &crate::htmlq::Element) {
        let raw = el
            .attr("src")
            .or_else(|| el.attr("data-src"))
            .or_else(|| el.attr("data-original"))
            .unwrap_or("");
        let Some(src) = self.resolve_url(raw) else {
            return;
        };
        let alt = collapse_ws(el.attr("alt").unwrap_or(""));
        self.out.push_str("![");
        self.out.push_str(&escape_md_label(&alt));
        self.out.push_str("](");
        self.out.push_str(&escape_md_url(&src));
        self.out.push(')');
    }

    fn emit_pre(&mut self, node: NodeRef<'_, Node>) {
        let lang = find_code_lang(node);
        let mut raw = String::new();
        collect_raw_text(node, &mut raw);
        let trimmed = raw.trim_matches('\n');
        if trimmed.trim().is_empty() {
            return;
        }
        self.ensure_blank_line();
        self.out.push_str("```");
        if let Some(l) = lang {
            self.out.push_str(&l);
        }
        self.out.push('\n');
        self.out.push_str(trimmed);
        self.out.push_str("\n```\n\n");
    }

    fn emit_inline_code(&mut self, node: NodeRef<'_, Node>) {
        let mut raw = String::new();
        collect_raw_text(node, &mut raw);
        if raw.contains('\n') && raw.trim().len() > 20 {
            self.ensure_blank_line();
            self.out.push_str("```\n");
            self.out.push_str(raw.trim_matches('\n'));
            self.out.push_str("\n```\n\n");
            return;
        }
        let clean = collapse_ws(&raw);
        if clean.is_empty() {
            return;
        }
        self.out.push('`');
        self.out.push_str(&clean);
        self.out.push('`');
    }

    fn emit_math(&mut self, node: NodeRef<'_, Node>) {
        if let Some(tex) = find_math_annotation(node) {
            let clean = tex.trim();
            if !clean.is_empty() {
                let is_block = node
                    .value()
                    .as_element()
                    .and_then(|e| e.attr("display"))
                    .is_some_and(|d| d.eq_ignore_ascii_case("block"));
                if is_block {
                    self.ensure_blank_line();
                    self.out.push_str("$$\n");
                    self.out.push_str(clean);
                    self.out.push_str("\n$$\n\n");
                } else {
                    self.out.push('$');
                    self.out.push_str(clean);
                    self.out.push('$');
                }
                return;
            }
        }
        let plain = collapse_ws(&self.collect_plain_text(node));
        if !plain.is_empty() {
            self.push_collapsed_text(&plain);
        }
    }

    fn emit_list_item(&mut self, node: NodeRef<'_, Node>) {
        self.ensure_newline();
        let depth = self.list_counters.len().saturating_sub(1);
        for _ in 0..depth {
            self.out.push_str("  ");
        }
        match self.list_counters.last_mut() {
            Some(Some(n)) => {
                self.out.push_str(&format!("{}. ", *n));
                *n += 1;
            }
            _ => self.out.push_str("- "),
        }
        for c in node.children() {
            self.node(c);
        }
        self.ensure_newline();
    }

    fn emit_table(&mut self, table_node: NodeRef<'_, Node>) {
        let mut rows: Vec<Vec<(usize, String)>> = Vec::new();
        let mut max_col_index = 0usize;
        let mut use_colindex = false;

        let mut row_nodes = Vec::new();
        collect_table_rows(table_node, &mut row_nodes);
        if row_nodes.is_empty() {
            return;
        }

        for rnode in row_nodes.into_iter().take(200) {
            let mut cell_nodes = Vec::new();
            collect_row_cells(rnode, &mut cell_nodes);
            if cell_nodes.is_empty() {
                continue;
            }
            let mut row_cells = Vec::new();
            let mut has_any_text = false;
            for cnode in cell_nodes.into_iter().take(40) {
                let col_idx = cnode
                    .value()
                    .as_element()
                    .and_then(|e| e.attr("aria-colindex"))
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if col_idx > 0 {
                    use_colindex = true;
                    if col_idx > max_col_index {
                        max_col_index = col_idx;
                    }
                }
                let cell_md = self.render_cell_md(cnode);
                if !cell_md.is_empty() {
                    has_any_text = true;
                }
                row_cells.push((col_idx, cell_md));
            }
            if has_any_text {
                rows.push(row_cells);
            }
        }

        if rows.is_empty() {
            return;
        }

        let max_row_len = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        let col_count = max_col_index.max(max_row_len);
        if col_count == 0 {
            return;
        }

        self.ensure_blank_line();
        for (ri, r) in rows.iter().enumerate() {
            let mut placed = vec![String::new(); col_count];
            let row_has_colindex = use_colindex && r.iter().any(|(ci, _)| *ci > 0);
            if row_has_colindex {
                for (ci, txt) in r {
                    if *ci > 0 && *ci <= col_count {
                        placed[*ci - 1] = txt.clone();
                    }
                }
            } else {
                for (i, (_, txt)) in r.iter().enumerate() {
                    if i < col_count {
                        placed[i] = txt.clone();
                    }
                }
            }
            self.out.push_str("| ");
            self.out.push_str(&placed.join(" | "));
            self.out.push_str(" |\n");
            if ri == 0 {
                self.out.push_str("| ");
                self.out.push_str(&vec!["---"; col_count].join(" | "));
                self.out.push_str(" |\n");
            }
        }
        self.out.push('\n');
    }

    fn render_cell_md(&self, cell_node: NodeRef<'_, Node>) -> String {
        let mut sub = DomMdConverter::new(self.current_base().cloned());
        sub.in_cell = true;
        for c in cell_node.children() {
            sub.node(c);
        }
        collapse_ws(&sub.out).replace('|', "\\|")
    }

    fn render_subtree(&self, node: NodeRef<'_, Node>) -> String {
        let mut sub = DomMdConverter::new(self.current_base().cloned());
        for c in node.children() {
            sub.node(c);
        }
        clean_md(&sub.out)
    }

    fn collect_plain_text(&self, node: NodeRef<'_, Node>) -> String {
        let mut buf = String::new();
        fn walk(n: NodeRef<'_, Node>, out: &mut String) {
            match n.value() {
                Node::Text(t) => {
                    out.push_str(&t.text);
                }
                Node::Element(el) => {
                    let tag = el.name().to_ascii_lowercase();
                    if SKIP_TAGS.contains(&tag.as_str())
                        || el.attr("aria-hidden") == Some("true")
                        || has_class(el, "katex-html")
                    {
                        return;
                    }
                    let is_block = BLOCK_TAGS.contains(&tag.as_str())
                        || matches!(
                            tag.as_str(),
                            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "br" | "li"
                        );
                    if is_block && !out.ends_with(' ') && !out.is_empty() {
                        out.push(' ');
                    }
                    for c in n.children() {
                        walk(c, out);
                    }
                    if is_block && !out.ends_with(' ') && !out.is_empty() {
                        out.push(' ');
                    }
                }
                _ => {
                    for c in n.children() {
                        walk(c, out);
                    }
                }
            }
        }
        walk(node, &mut buf);
        buf
    }
}

fn is_aria_table(el: &crate::htmlq::Element) -> bool {
    matches!(el.attr("role"), Some("table") | Some("grid"))
}

fn collect_table_rows<'a>(root: NodeRef<'a, Node>, out: &mut Vec<NodeRef<'a, Node>>) {
    for c in root.children() {
        if let Node::Element(el) = c.value() {
            let tag = el.name().to_ascii_lowercase();
            if tag == "table" || is_aria_table(el) {
                continue; // skip nested tables
            }
            if tag == "tr" || el.attr("role") == Some("row") {
                out.push(c);
                continue;
            }
            collect_table_rows(c, out);
        }
    }
}

fn collect_row_cells<'a>(row: NodeRef<'a, Node>, out: &mut Vec<NodeRef<'a, Node>>) {
    for c in row.children() {
        if let Node::Element(el) = c.value() {
            let tag = el.name().to_ascii_lowercase();
            if tag == "table" || is_aria_table(el) {
                continue;
            }
            if tag == "td"
                || tag == "th"
                || matches!(
                    el.attr("role"),
                    Some("cell") | Some("columnheader") | Some("gridcell")
                )
            {
                out.push(c);
                continue;
            }
            collect_row_cells(c, out);
        }
    }
}

fn has_class(el: &crate::htmlq::Element, target: &str) -> bool {
    el.attr("class")
        .is_some_and(|c| c.split_whitespace().any(|tok| tok == target))
}

fn is_hidden_in_cell(el: &crate::htmlq::Element) -> bool {
    if el.attr("hidden").is_some() {
        return true;
    }
    if let Some(style) = el.attr("style") {
        let lower = style.to_ascii_lowercase();
        if lower.split(';').any(|d| {
            d.split_once(':').is_some_and(|(k, v)| {
                k.trim() == "display" && v.trim().trim_end_matches("!important").trim() == "none"
            })
        }) {
            return true;
        }
    }
    if let Some(cls) = el.attr("class") {
        for tok in cls.split_whitespace() {
            let low = tok.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "sr-only"
                    | "visually-hidden"
                    | "visuallyhidden"
                    | "cdk-visually-hidden"
                    | "a11y-hidden"
            ) || low.ends_with("-visuallyhidden")
                || low.ends_with("_visuallyhidden")
            {
                return true;
            }
        }
    }
    false
}

fn find_code_lang(pre: NodeRef<'_, Node>) -> Option<String> {
    let mut stack = vec![pre];
    while let Some(n) = stack.pop() {
        if let Node::Element(el) = n.value() {
            if let Some(cls) = el.attr("class") {
                for tok in cls.split_whitespace() {
                    if let Some(lang) = tok
                        .strip_prefix("language-")
                        .or_else(|| tok.strip_prefix("lang-"))
                    {
                        if !lang.is_empty() {
                            return Some(lang.to_string());
                        }
                    }
                }
            }
        }
        for c in n.children() {
            if c.value().is_element() {
                stack.push(c);
            }
        }
    }
    None
}

fn find_math_annotation(node: NodeRef<'_, Node>) -> Option<String> {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if let Node::Element(el) = n.value() {
            if el.name().eq_ignore_ascii_case("annotation")
                && el
                    .attr("encoding")
                    .is_some_and(|e| e.to_ascii_lowercase().contains("tex"))
            {
                let mut buf = String::new();
                collect_raw_text(n, &mut buf);
                return Some(buf);
            }
        }
        for c in n.children() {
            stack.push(c);
        }
    }
    None
}

fn collect_raw_text(node: NodeRef<'_, Node>, out: &mut String) {
    match node.value() {
        Node::Text(t) => out.push_str(&t.text),
        Node::Element(el) if SKIP_TAGS.contains(&el.name().to_ascii_lowercase().as_str()) => {}
        _ => {
            for c in node.children() {
                collect_raw_text(c, out);
            }
        }
    }
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn is_symbol_only(s: &str) -> bool {
    s.chars().all(|c| !c.is_alphanumeric())
}

fn escape_md_label(s: &str) -> String {
    s.replace('[', "\\[").replace(']', "\\]")
}

fn escape_md_url(s: &str) -> String {
    s.replace('(', "%28")
        .replace(')', "%29")
        .replace(' ', "%20")
}

fn clean_md(s: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for line in s.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push("");
            }
        } else {
            blank_run = 0;
            lines.push(trimmed);
        }
    }
    while lines.last() == Some(&"") {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_exported(html: &str, base: &str) -> ExportedDom {
        ExportedDom {
            html: html.to_string(),
            base_url: base.to_string(),
            truncated: false,
            inlined_frames: 0,
        }
    }

    #[test]
    fn resolves_relative_links_and_frame_scoped_base_url() {
        let exp = mk_exported(
            r##"<html><body>
            <h2><a href="#intro">Introduction</a></h2>
            <p>See <a href="/docs/guide">Guide</a>.</p>
            <div data-diting-frame-url="https://sub.example.com/app/page.html">
                <a href="item.html">Item</a>
                <img src="pic.jpg" alt="Pic">
            </div>
            </body></html>"##,
            "https://example.com/root/index.html",
        );
        let md = convert_exported_dom(&exp, &MdConvertOptions::default());
        assert!(
            md.contains("## Introduction"),
            "heading self-link stripped: {md}"
        );
        assert!(
            md.contains("[Guide](https://example.com/docs/guide)"),
            "root relative link resolved: {md}"
        );
        assert!(
            md.contains("[Item](https://sub.example.com/app/item.html)"),
            "frame relative link resolved: {md}"
        );
        assert!(
            md.contains("![Pic](https://sub.example.com/app/pic.jpg)"),
            "frame relative img resolved: {md}"
        );
    }

    #[test]
    fn converts_aria_grid_with_colindex_and_cell_links() {
        let exp = mk_exported(
            r#"<div role="grid">
                <div role="row">
                    <div role="columnheader" aria-colindex="1">Pkg</div>
                    <div role="columnheader" aria-colindex="2">Ver</div>
                </div>
                <div role="row">
                    <div role="cell" aria-colindex="1"><a href="/pkg/rust">rust</a></div>
                    <div role="cell" aria-colindex="2">1.85</div>
                </div>
            </div>"#,
            "https://arch.example.org/",
        );
        let md = convert_exported_dom(&exp, &MdConvertOptions::default());
        assert!(md.contains("| Pkg | Ver |"), "got: {md}");
        assert!(
            md.contains("| [rust](https://arch.example.org/pkg/rust) | 1.85 |"),
            "got: {md}"
        );
    }

    #[test]
    fn separates_card_link_blocks_and_button_boundaries() {
        let exp = mk_exported(
            r#"<a href="/show/1"><h3>Show Title</h3><p>Subtitle</p></a>
            <div class="review"><p>Great product.</p><button>Load More</button></div>"#,
            "https://example.com/",
        );
        let md = convert_exported_dom(&exp, &MdConvertOptions::default());
        assert!(
            md.contains("[Show Title<br>Subtitle](https://example.com/show/1)"),
            "card blocks separated: {md}"
        );
        assert!(
            md.contains("Great product.\nLoad More") || md.contains("Great product.\n\nLoad More"),
            "button kept on own line: {md}"
        );
    }

    #[test]
    fn handles_partial_colindex_and_hides_cell_sr_only_sort_labels() {
        let exp = mk_exported(
            r#"<div role="grid">
                <div role="row">
                    <div role="columnheader">Name<span class="MuiTableSortLabel-visuallyHidden">sorted descending</span></div>
                    <div role="columnheader">Score<span style="display: none">hidden</span></div>
                </div>
                <div role="row">
                    <div role="gridcell" aria-colindex="1">Alice</div>
                    <div role="gridcell" aria-colindex="2">99</div>
                </div>
            </div>"#,
            "https://example.org/",
        );
        let md = convert_exported_dom(&exp, &MdConvertOptions::default());
        assert!(md.contains("| Name | Score |"), "got: {md}");
        assert!(md.contains("| Alice | 99 |"), "got: {md}");
        assert!(!md.contains("sorted descending"), "got: {md}");
        assert!(!md.contains("hidden"), "got: {md}");
    }
}
