use std::collections::HashSet;
use std::fmt::Write as _;

use crate::{Dom, NodeKind};

/// True when a DOM node is non-rendered (hidden / comment / script / template)
/// so table-inspection passes must not descend into its children.
fn skip_subtree(kind: NodeKind<'_>) -> bool {
    matches!(
        kind,
        NodeKind::Other
            | NodeKind::Text(_)
            | NodeKind::Element("head" | "script" | "style" | "noscript" | "template")
    )
}

enum Visit {
    Continue,
    SkipChildren,
    Found,
}

fn any_descendant_element<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    depth: usize,
    limit: usize,
    mut visit: impl FnMut(D::NodeId, &str, usize) -> Visit,
) -> bool {
    let mut stack = vec![(dom.children(root), depth + 1)];
    while let Some((mut children, depth)) = stack.pop() {
        if depth >= limit {
            continue;
        }
        let Some(node) = children.next() else {
            continue;
        };
        stack.push((children, depth));
        let kind = dom.node_kind(node);
        if skip_subtree(kind) {
            continue;
        }
        if let NodeKind::Element(tag) = kind {
            match visit(node, tag, depth) {
                Visit::Found => return true,
                Visit::SkipChildren => continue,
                Visit::Continue => {}
            }
        }
        stack.push((dom.children(node), depth + 1));
    }
    false
}

pub(crate) fn needed<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    depth: usize,
    limit: usize,
) -> bool {
    any_descendant_element(dom, root, depth, limit, |node, tag, d| {
        if tag == "tr"
            && crate::table::is_empty_colspan_or_aux_thead_row(dom, node, d, limit, false)
        {
            return Visit::SkipChildren;
        }
        if matches!(
            tag,
            "table"
                | "pre"
                | "blockquote"
                | "ul"
                | "ol"
                | "li"
                | "hr"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
        ) || (matches!(tag, "td" | "th")
            && ["rowspan", "colspan"].iter().any(|attr| {
                dom.attribute(node, attr).is_some_and(|value| {
                    crate::table::needs_span_fallback(
                        dom,
                        node,
                        attr,
                        value,
                        limit.saturating_sub(d),
                    )
                })
            }))
        {
            return Visit::Found;
        }
        Visit::Continue
    })
}

pub(crate) fn requires_table_structure<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    depth: usize,
    limit: usize,
) -> bool {
    if dom.attribute(root, "role").is_some_and(|role| {
        matches!(
            role.trim_matches(crate::writer::is_space)
                .to_ascii_lowercase()
                .as_str(),
            "table" | "grid" | "treegrid"
        )
    }) {
        return true;
    }
    any_descendant_element(dom, root, depth, limit, |node, tag, d| {
        if tag == "table"
            || (tag == "tr"
                && crate::table::is_empty_colspan_or_aux_thead_row(dom, node, d, limit, false))
        {
            return Visit::SkipChildren;
        }
        if matches!(tag, "th" | "thead" | "caption")
            || (matches!(tag, "td" | "th")
                && (dom
                    .attribute(node, "scope")
                    .is_some_and(|value| !value.trim().is_empty())
                    || dom
                        .attribute(node, "headers")
                        .is_some_and(|value| !value.trim().is_empty())
                    || ["rowspan", "colspan"].into_iter().any(|name| {
                        dom.attribute(node, name)
                            .is_some_and(|value| crate::table::has_cell_span(name, value))
                    })))
        {
            return Visit::Found;
        }
        Visit::Continue
    })
}

pub(crate) fn has_cells<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    depth: usize,
    limit: usize,
) -> bool {
    any_descendant_element(dom, root, depth, limit, |_, tag, _| {
        if matches!(tag, "th" | "td") {
            Visit::Found
        } else {
            Visit::Continue
        }
    })
}

#[derive(Clone, Copy)]
enum TextMode {
    Normal,
    Code,
    Pre,
}

enum Task<Id, Children> {
    Node(Id, usize, TextMode),
    Siblings(Children, usize, TextMode),
    MathSiblings(Children, usize, TextMode),
    Close(String),
    EndTable,
    EndPicture,
    Fallback(String, usize),
    Literal(&'static str),
}

pub(crate) struct FormattingContext {
    pub(crate) in_link: bool,
    pub(crate) wrapped_block: bool,
}

pub(crate) fn render<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    depth: usize,
    options: &crate::Options,
    anchor_targets: &crate::anchors::Targets,
    emitted_anchors: &mut HashSet<String>,
    formatting: FormattingContext,
) -> crate::content::Html {
    let mut in_link = formatting.in_link;
    let limit = options.max_depth;
    let default_language = options.default_code_language.as_deref();
    let inline_root = matches!(dom.node_kind(root), NodeKind::Element("code"));
    let keep_source_lines =
        !formatting.wrapped_block && matches!(dom.node_kind(root), NodeKind::Element("pre"));
    let mut text_escaper = TextEscaper {
        inline_root,
        keep_newlines: keep_source_lines,
        preformatted_code: options.preformatted_code,
        trailing_cr: false,
        suppress_leading_space: false,
    };
    let mut output = String::new();
    let mut content = crate::content::Content::default();
    let mut table_modes = Vec::new();
    // Each entry corresponds to an open `<td>`/`<th>` and records whether `<p>`
    // paragraphs or `<br>` line breaks inside that cell should be preserved
    // (true for multi-paragraph or multi-break prose/transcript cells, false
    // for compact single-value data-table cells).
    let mut cell_flags: Vec<CellFlags> = Vec::new();
    let mut picture_sources = Vec::new();
    let mut tasks = vec![Task::Node(root, depth, TextMode::Normal)];
    while let Some(task) = tasks.pop() {
        match task {
            Task::Literal(value) => {
                if value == " " && output.ends_with([' ', '\n', '>']) {
                    continue;
                }
                output.push_str(value);
            }
            Task::EndTable => {
                table_modes.pop();
            }
            Task::EndPicture => {
                picture_sources.pop();
            }
            Task::Fallback(label, before) => {
                if content.mark() == before {
                    content.text(&label);
                    if !output.ends_with([' ', '\n', '>']) {
                        output.push(' ');
                    }
                    text_escaper.write(&label, &mut output, TextMode::Normal);
                    output.push(' ');
                }
            }
            Task::Close(tag) => {
                if tag == "a" {
                    in_link = false;
                }
                if matches!(tag.as_str(), "td" | "th") {
                    cell_flags.pop();
                    while output.ends_with(' ') {
                        output.pop();
                    }
                }
                if matches!(tag.as_str(), "table" | "thead" | "tbody" | "tfoot") {
                    begin_html_line(&mut output);
                }
                output.push_str("</");
                output.push_str(&tag);
                output.push('>');
            }
            Task::Siblings(mut children, depth, mode) => {
                if let Some(node) = Iterator::next(&mut children) {
                    tasks.push(Task::Siblings(children, depth, mode));
                    tasks.push(Task::Node(node, depth, mode));
                }
            }
            Task::MathSiblings(mut children, depth, mode) => {
                if let Some(node) = Iterator::next(&mut children) {
                    tasks.push(Task::MathSiblings(children, depth, mode));
                    if !crate::mathml::is_hidden_alternative(dom, node) {
                        tasks.push(Task::Node(node, depth, mode));
                    }
                }
            }
            Task::Node(node, depth, mode) => {
                if depth >= limit
                    || (!matches!(mode, TextMode::Pre)
                        && crate::visibility::nonrendered_serialized_state(dom, node))
                {
                    continue;
                }
                let code = !matches!(mode, TextMode::Normal);
                if code && crate::content::is_code_control(dom, node) {
                    continue;
                }
                if let NodeKind::Element(tag) = dom.node_kind(node) {
                    let owns_boundaries = allowed(tag) && crate::structure::owns_boundaries(tag);
                    if !code && dom.has_block_layout(node) && !owns_boundaries {
                        if !cell_flags.is_empty() {
                            if !output.ends_with([' ', '\n', '>']) {
                                output.push(' ');
                            }
                            tasks.push(Task::Literal(" "));
                        } else {
                            output.push_str("<div>");
                            tasks.push(Task::Close("div".to_owned()));
                        }
                    } else if !code && dom.has_text_boundary(node) && !owns_boundaries {
                        if !output.ends_with([' ', '\n', '>']) {
                            output.push(' ');
                        }
                        tasks.push(Task::Literal(" "));
                    }
                }
                let mode = match dom.node_kind(node) {
                    NodeKind::Element("pre") => TextMode::Pre,
                    NodeKind::Element("code") if matches!(mode, TextMode::Normal) => {
                        text_escaper.trailing_cr = false;
                        TextMode::Code
                    }
                    _ => mode,
                };
                let code = !matches!(mode, TextMode::Normal);
                if let NodeKind::Element(tag) = dom.node_kind(node)
                    && !allowed(tag)
                {
                    for id in anchor_targets.targets(dom, node) {
                        if emitted_anchors.insert(id.to_owned()) {
                            output.push_str(&crate::anchors::markup(id));
                        }
                    }
                }
                match dom.node_kind(node) {
                    NodeKind::Text(text) => {
                        if !text.is_empty()
                            && matches!(mode, TextMode::Code)
                            && options.preformatted_code
                        {
                            content.object();
                        } else {
                            content.text(text);
                        }
                        text_escaper.write(text, &mut output, mode);
                    }
                    NodeKind::Element(
                        "head" | "title" | "script" | "style" | "noscript" | "template",
                    )
                    | NodeKind::Other => {}
                    NodeKind::Element(tag) if crate::mathml::is_math_element(tag) => {
                        text_escaper.trailing_cr = false;
                        content.object();
                        for id in crate::anchors::within(dom, node, limit - depth, anchor_targets) {
                            if emitted_anchors.insert(id.clone()) {
                                output.push_str(&crate::anchors::markup(&id));
                            }
                        }
                        if let Some(tex) = crate::mathml::render_tex(dom, node, limit - depth) {
                            for ch in tex.chars() {
                                escape_character(ch, &mut output);
                            }
                        } else {
                            output.push_str(&crate::mathml::render(dom, node, limit - depth));
                        }
                    }
                    NodeKind::Element("input") => {
                        if let Some(value) = crate::form::input_text(dom, node) {
                            content.text(value);
                            output.push(' ');
                            text_escaper.write(value, &mut output, mode);
                            output.push(' ');
                        }
                    }
                    NodeKind::Element("textarea") => {
                        if let Some(value) = dom.control_value(node) {
                            content.text(value);
                            text_escaper.write(value, &mut output, mode);
                        } else {
                            tasks.push(Task::Siblings(dom.children(node), depth + 1, mode));
                        }
                    }
                    NodeKind::Element(tag) => {
                        if tag == "table" {
                            table_modes.push(crate::table::is_presentational(dom, node));
                            tasks.push(Task::EndTable);
                        }
                        if tag == "picture" {
                            picture_sources
                                .push(crate::media::picture_source(dom, node, depth, limit));
                            tasks.push(Task::EndPicture);
                        }
                        if matches!(tag, "colgroup" | "col") && !table_modes.is_empty() {
                            continue;
                        }
                        if tag == "img" {
                            if let Some(tex) = crate::math::image_tex(dom, node) {
                                content.object();
                                for ch in tex.chars() {
                                    escape_character(ch, &mut output);
                                }
                                continue;
                            }
                            let label = crate::content::image_label(dom, node);
                            let title = dom.attribute(node, "title");
                            if !cell_flags.is_empty()
                                && label.is_empty()
                                && title.is_none_or(|t| t.trim().is_empty())
                            {
                                continue;
                            }
                            let targets: Vec<_> = anchor_targets
                                .targets(dom, node)
                                .into_iter()
                                .filter(|id| emitted_anchors.insert((*id).to_owned()))
                                .collect();
                            let pic_src = picture_sources.last().copied().flatten();
                            if let Some(src) = crate::media::source(dom, node, pic_src) {
                                content.object();
                                for id in targets.iter().skip(1) {
                                    output.push_str(&crate::anchors::markup(id));
                                }
                                output.push_str("<img src=\"");
                                escape_attribute(src, &mut output);
                                output.push_str("\" alt=\"");
                                escape_attribute(label, &mut output);
                                output.push('"');
                                if let Some(id) = targets.first() {
                                    output.push_str(" id=\"");
                                    escape_attribute(id, &mut output);
                                    output.push('"');
                                }
                                if let Some(title) = dom.attribute(node, "title") {
                                    output.push_str(" title=\"");
                                    escape_attribute(title, &mut output);
                                    output.push('"');
                                }
                                output.push('>');
                            } else {
                                content.text(label);
                                for id in targets {
                                    output.push_str(&crate::anchors::markup(id));
                                }
                                text_escaper.write(label, &mut output, mode);
                            }
                            continue;
                        }
                        if matches!(tag, "iframe" | "video" | "audio") {
                            let urls = crate::media::sources(dom, node, tag, depth, limit);
                            let poster = crate::media::poster(dom, node, tag);
                            if !urls.is_empty() || poster.is_some() {
                                content.object();
                                let block = tag == "audio" && !code;
                                output.push_str(if block { "<div>" } else { " " });
                                if let Some(poster) = poster {
                                    output.push_str("<img src=\"");
                                    escape_attribute(poster, &mut output);
                                    output.push_str("\" alt=\"");
                                    escape_attribute(
                                        &crate::media::poster_label(dom, node),
                                        &mut output,
                                    );
                                    output.push_str("\"> ");
                                }
                                let has_source = !urls.is_empty();
                                for url in urls {
                                    if in_link {
                                        text_escaper.write(
                                            crate::media::label(dom, node, tag),
                                            &mut output,
                                            mode,
                                        );
                                        output.push_str(" (");
                                        text_escaper.write(url, &mut output, mode);
                                        output.push_str(") ");
                                    } else {
                                        output.push_str("<a href=\"");
                                        escape_attribute(url, &mut output);
                                        output.push_str("\">");
                                        text_escaper.write(
                                            crate::media::label(dom, node, tag),
                                            &mut output,
                                            mode,
                                        );
                                        output.push_str("</a> ");
                                    }
                                }
                                if block {
                                    output.push_str("</div>");
                                }
                                if has_source {
                                    continue;
                                }
                            }
                        }
                        let expanded = table_modes.last() == Some(&true)
                            && matches!(
                                tag,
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
                            );
                        let link_href = if tag == "a" {
                            crate::media::link_href(dom, node)
                        } else {
                            None
                        };
                        let flags = cell_flags.last().copied().unwrap_or(CellFlags {
                            keep_p: true,
                            keep_br: true,
                        });
                        let unwrapped_in_cell = !cell_flags.is_empty()
                            && !code
                            && (matches!(
                                tag,
                                "div"
                                    | "span"
                                    | "b"
                                    | "strong"
                                    | "em"
                                    | "i"
                                    | "s"
                                    | "strike"
                                    | "del"
                                    | "button"
                                    | "center"
                            ) || (tag == "p" && !flags.keep_p)
                                || (tag == "br" && !flags.keep_br));
                        let retained = if expanded && matches!(tag, "colgroup" | "col") {
                            None
                        } else if expanded {
                            Some("div")
                        } else if unwrapped_in_cell {
                            if matches!(tag, "p" | "div" | "br" | "center") {
                                if !output.ends_with([' ', '\n', '>']) {
                                    output.push(' ');
                                }
                                if tag != "br" {
                                    tasks.push(Task::Literal(" "));
                                }
                            }
                            None
                        } else if allowed(tag)
                            && (tag != "a" || (!in_link && link_href.is_some()))
                            && (tag != "span"
                                || !anchor_targets.targets(dom, node).is_empty()
                                || dom.attribute(node, "title").is_some())
                        {
                            Some(tag)
                        } else {
                            None
                        };
                        if let Some(tag) = retained {
                            if matches!(tag, "br" | "hr") {
                                content.object();
                            }
                            in_link |= tag == "a";
                            if matches!(tag, "td" | "th") {
                                cell_flags.push(cell_prose_flags(
                                    dom,
                                    node,
                                    limit.saturating_sub(depth),
                                ));
                                text_escaper.suppress_leading_space = true;
                            } else {
                                text_escaper.suppress_leading_space = false;
                            }
                            if matches!(
                                tag,
                                "table" | "thead" | "tbody" | "tfoot" | "tr" | "caption"
                            ) || (tag == "p" && !cell_flags.is_empty())
                            {
                                begin_html_line(&mut output);
                            }
                            let targets: Vec<_> = anchor_targets
                                .targets(dom, node)
                                .into_iter()
                                .filter(|id| emitted_anchors.insert((*id).to_owned()))
                                .collect();
                            for id in targets.iter().skip(1) {
                                output.push_str(&crate::anchors::markup(id));
                            }
                            output.push('<');
                            output.push_str(tag);
                            for name in [
                                "rowspan", "colspan", "scope", "headers", "href", "src", "alt",
                                "title", "start", "reversed", "value", "label", "selected",
                                "multiple", "disabled", "open", "span",
                            ] {
                                if expanded
                                    && matches!(name, "rowspan" | "colspan" | "scope" | "headers")
                                {
                                    continue;
                                }
                                let image_source = if name == "src" && tag == "img" {
                                    let pic_src = picture_sources.last().copied().flatten();
                                    crate::media::source(dom, node, pic_src)
                                } else {
                                    None
                                };
                                let value = if name == "href" && tag == "a" {
                                    link_href
                                } else if name == "src" && tag == "img" {
                                    image_source
                                } else {
                                    dom.attribute(node, name)
                                };
                                if let Some(value) = value {
                                    if (name == "href"
                                        && tag != "a"
                                        && !crate::media::safe_link_url(value))
                                        || (name == "src" && !crate::media::safe_url(value, true))
                                    {
                                        continue;
                                    }
                                    output.push(' ');
                                    output.push_str(name);
                                    output.push_str("=\"");
                                    escape_attribute(value, &mut output);
                                    output.push('"');
                                }
                            }
                            if let Some(id) = targets.first() {
                                output.push_str(" id=\"");
                                escape_attribute(id, &mut output);
                                output.push('"');
                            }
                            let language = if tag == "pre" {
                                crate::content::code_language(dom, node, default_language)
                            } else if tag == "code" {
                                crate::content::class_language(dom.attribute(node, "class"))
                            } else {
                                None
                            };
                            if let Some(language) =
                                language.and_then(|value| value.split_ascii_whitespace().next())
                            {
                                output.push_str(" class=\"language-");
                                escape_attribute(language, &mut output);
                                output.push('"');
                            }
                            output.push('>');
                            if tag == "pre" {
                                output.push('\n');
                            }
                            if matches!(tag, "br" | "hr" | "img" | "col") {
                                if tag == "br" && !cell_flags.is_empty() {
                                    output.push('\n');
                                    text_escaper.suppress_leading_space = true;
                                }
                                continue;
                            }
                            tasks.push(Task::Close(tag.to_owned()));
                        } else {
                            for id in anchor_targets.targets(dom, node) {
                                if emitted_anchors.insert(id.to_owned()) {
                                    output.push_str(&crate::anchors::markup(id));
                                }
                            }
                        }
                        if crate::mathml::primary_alternative(dom, node, limit - depth).is_some() {
                            for id in
                                crate::anchors::within(dom, node, limit - depth, anchor_targets)
                            {
                                if emitted_anchors.insert(id.clone()) {
                                    output.push_str(&crate::anchors::markup(&id));
                                }
                            }
                            tasks.push(Task::MathSiblings(dom.children(node), depth + 1, mode));
                        } else {
                            if matches!(mode, TextMode::Normal)
                                && let Some(label) =
                                    crate::content::fallback_text(dom, node, limit - depth)
                            {
                                tasks.push(Task::Fallback(label, content.mark()));
                            }
                            tasks.push(Task::Siblings(dom.children(node), depth + 1, mode));
                        }
                    }
                    NodeKind::Document => {
                        tasks.push(Task::Siblings(dom.children(node), depth + 1, mode))
                    }
                }
            }
        }
    }
    crate::content::Html {
        markup: output,
        has_content: content.mark() != 0,
    }
}

fn allowed(tag: &str) -> bool {
    crate::structure::is_structural_block(tag)
        || matches!(
            tag,
            "select"
                | "colgroup"
                | "col"
                | "optgroup"
                | "option"
                | "button"
                | "span"
                | "a"
                | "img"
                | "br"
                | "hr"
                | "strong"
                | "b"
                | "em"
                | "i"
                | "s"
                | "strike"
                | "del"
                | "sup"
                | "sub"
                | "code"
        )
}

pub(crate) fn escape_attribute(text: &str, output: &mut String) {
    for ch in text.chars() {
        if ch == '|' {
            output.push_str("&#124;");
        } else {
            escape_character(ch, output);
        }
    }
}

fn escape_character(ch: char, output: &mut String) {
    match ch {
        '&' => output.push_str("&amp;"),
        '<' => output.push_str("&lt;"),
        '>' => output.push_str("&gt;"),
        '"' => output.push_str("&quot;"),
        '`' => output.push_str("&#96;"),
        '\n' => output.push_str("&#10;"),
        '\r' => output.push_str("&#13;"),
        _ => output.push(ch),
    }
}

struct TextEscaper {
    inline_root: bool,
    keep_newlines: bool,
    preformatted_code: bool,
    trailing_cr: bool,
    suppress_leading_space: bool,
}

impl TextEscaper {
    fn write(&mut self, text: &str, output: &mut String, mode: TextMode) {
        let code = !matches!(mode, TextMode::Normal);
        let normalize_newlines = matches!(mode, TextMode::Code) && self.preformatted_code;
        for ch in text.chars() {
            let previous_cr = self.trailing_cr;
            self.trailing_cr = normalize_newlines && ch == '\r';
            if normalize_newlines && ch == '\n' && previous_cr {
                continue;
            }
            let ch = if normalize_newlines && matches!(ch, '\r' | '\n') {
                ' '
            } else {
                ch
            };
            if !code && matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000c}') {
                if !self.suppress_leading_space && !output.ends_with([' ', '\n']) {
                    output.push(' ');
                }
                continue;
            }
            self.suppress_leading_space = false;
            if self.keep_newlines && code && ch == '\n' {
                output.push(ch);
            } else if code && self.inline_root && ch.is_ascii_punctuation() {
                write!(output, "&#{};", ch as u32).expect("writing to String");
            } else {
                escape_character(ch, output);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct CellFlags {
    keep_p: bool,
    keep_br: bool,
}

fn cell_prose_flags<D: Dom + ?Sized>(
    dom: &D,
    cell: D::NodeId,
    remaining_limit: usize,
) -> CellFlags {
    let mut p_count = 0usize;
    let mut br_count = 0usize;
    let mut stack = vec![(dom.children(cell), 1usize)];
    let mut visits = 0usize;
    while let Some((mut children, depth)) = stack.pop() {
        if depth >= remaining_limit || visits > 2048 {
            continue;
        }
        let Some(node) = children.next() else {
            continue;
        };
        stack.push((children, depth));
        visits += 1;
        if let NodeKind::Element(tag) = dom.node_kind(node) {
            if tag == "table"
                || matches!(tag, "head" | "script" | "style" | "noscript" | "template")
            {
                continue;
            }
            if tag == "p" {
                p_count += 1;
            } else if tag == "br" {
                br_count += 1;
            }
            if p_count >= 4 && br_count >= 4 {
                break;
            }
            stack.push((dom.children(node), depth + 1));
        }
    }
    let keep_p = p_count >= 4;
    let keep_br = keep_p || br_count >= 4;
    CellFlags { keep_p, keep_br }
}

fn begin_html_line(output: &mut String) {
    while output.ends_with(' ') {
        output.pop();
    }
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
}
