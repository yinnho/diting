use crate::{Dom, NodeKind};
use std::fmt::Write as _;

/// True when `tag` is a MathML root element (`<math>`, `<mml:math>`, `<m:math>`).
pub(crate) fn is_math_element(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("math")
        || tag
            .rsplit_once(':')
            .is_some_and(|(_, local)| local.eq_ignore_ascii_case("math"))
}

fn math_local(tag: &str) -> &str {
    tag.rsplit_once(':').map_or(tag, |(_, local)| local)
}

/// Math renderers often pair semantic MathML with an aria-hidden visual copy.
pub(crate) fn primary_alternative<D: Dom + ?Sized>(
    dom: &D,
    node: D::NodeId,
    limit: usize,
) -> Option<D::NodeId> {
    let mut primary = None;
    let mut alternative = false;
    for id in dom.children(node) {
        if ignorable(dom.node_kind(id)) {
            continue;
        }
        if is_hidden_alternative(dom, id) {
            alternative = true;
            continue;
        }
        if primary.is_some() {
            return None;
        }
        let mut candidate = id;
        let mut found = None;
        for _ in 1..limit.min(9) {
            if matches!(dom.node_kind(candidate), NodeKind::Element(tag) if is_math_element(tag)) {
                found = Some(id);
                break;
            }
            let mut single = None;
            for id in dom.children(candidate) {
                if ignorable(dom.node_kind(id)) {
                    continue;
                }
                if single.is_some() {
                    return None;
                }
                single = Some(id);
            }
            candidate = single?;
        }
        primary = Some(found?);
    }
    if alternative {
        primary
    } else {
        None
    }
}

pub(crate) fn is_hidden_alternative<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    matches!(dom.node_kind(node), NodeKind::Element(_))
        && dom
            .attribute(node, "aria-hidden")
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

fn ignorable(kind: NodeKind<'_>) -> bool {
    matches!(kind, NodeKind::Other)
        || matches!(kind, NodeKind::Text(text) if text.trim().is_empty())
}

/// Convert a `<math>` (or namespaced `<mml:math>` / `<m:math>`) subtree into a
/// delimited LaTeX string (`$...$` or `$$...$$`).
///
/// Prefers an explicit `<annotation encoding="application/x-tex">` (or `TeX` /
/// `LaTeX` encoding) when present, then a non-empty `alttext` attribute, and
/// otherwise translates Presentation MathML to LaTeX.
pub(crate) fn render_tex<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    max_depth: usize,
) -> Option<String> {
    let is_display = dom
        .attribute(root, "display")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("block"));
    let depth_limit = max_depth.min(64);
    if depth_limit == 0 {
        return None;
    }

    if let Some(tex) = find_tex_annotation(dom, root, depth_limit) {
        return crate::math::format_tex(&tex, is_display);
    }
    if let Some(alt) = dom
        .attribute(root, "alttext")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(formatted) = crate::math::format_tex(alt, is_display) {
            return Some(formatted);
        }
    }

    let mut out = String::new();
    let mut budget = MathBudget::default();
    render_node_tex(dom, root, 0, depth_limit, &mut budget, &mut out);
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return None;
    }
    crate::math::format_tex(trimmed, is_display)
}

const MAX_MATHML_NODES: usize = 4096;
const MAX_MATHML_BYTES: usize = 65_536;

#[derive(Default)]
struct MathBudget {
    visited: usize,
    emitted: usize,
}

impl MathBudget {
    fn step(&mut self) -> bool {
        if self.visited >= MAX_MATHML_NODES || self.emitted >= MAX_MATHML_BYTES {
            return false;
        }
        self.visited += 1;
        true
    }

    fn note_bytes(&mut self, added: usize) {
        self.emitted = self.emitted.saturating_add(added);
    }
}

fn find_tex_annotation<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    max_depth: usize,
) -> Option<String> {
    let mut stack = vec![(root, 0usize)];
    let mut visited = 0usize;
    while let Some((node, depth)) = stack.pop() {
        if depth >= max_depth || visited > 2048 {
            continue;
        }
        visited += 1;
        if let NodeKind::Element(tag) = dom.node_kind(node) {
            let local = math_local(tag);
            if local.eq_ignore_ascii_case("annotation") {
                let is_tex = dom.attribute(node, "encoding").is_some_and(|enc| {
                    let lower = enc.to_ascii_lowercase();
                    lower.contains("tex")
                });
                if is_tex {
                    let text = collect_plain_text(dom, node, max_depth.saturating_sub(depth));
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_owned());
                    }
                }
                continue;
            }
            if local.eq_ignore_ascii_case("script") || local.eq_ignore_ascii_case("style") {
                continue;
            }
            let children: Vec<_> = dom.children(node).collect();
            for child in children.into_iter().rev() {
                stack.push((child, depth + 1));
            }
        }
    }
    None
}

fn collect_plain_text<D: Dom + ?Sized>(dom: &D, root: D::NodeId, max_depth: usize) -> String {
    let mut out = String::new();
    let mut stack = vec![(root, 0usize)];
    let mut visited = 0usize;
    while let Some((node, depth)) = stack.pop() {
        if depth >= max_depth || visited >= MAX_MATHML_NODES || out.len() >= MAX_MATHML_BYTES {
            continue;
        }
        visited += 1;
        match dom.node_kind(node) {
            NodeKind::Text(t) => {
                let rem = MAX_MATHML_BYTES.saturating_sub(out.len());
                if t.len() <= rem {
                    out.push_str(t);
                } else {
                    let mut end = rem;
                    while end > 0 && !t.is_char_boundary(end) {
                        end -= 1;
                    }
                    out.push_str(&t[..end]);
                }
            }
            NodeKind::Element(_) | NodeKind::Document => {
                let children: Vec<_> = dom.children(node).collect();
                for child in children.into_iter().rev() {
                    stack.push((child, depth + 1));
                }
            }
            NodeKind::Other => {}
        }
    }
    out
}

fn element_children<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> Vec<D::NodeId> {
    dom.children(node)
        .filter(|&c| matches!(dom.node_kind(c), NodeKind::Element(_)))
        .collect()
}

fn render_child_to_string<D: Dom + ?Sized>(
    dom: &D,
    node: D::NodeId,
    depth: usize,
    max_depth: usize,
    budget: &mut MathBudget,
) -> String {
    let mut buf = String::new();
    render_node_tex(dom, node, depth, max_depth, budget, &mut buf);
    buf.trim().to_owned()
}

fn render_node_tex<D: Dom + ?Sized>(
    dom: &D,
    node: D::NodeId,
    depth: usize,
    max_depth: usize,
    budget: &mut MathBudget,
    out: &mut String,
) {
    if depth >= max_depth || !budget.step() || out.len() >= MAX_MATHML_BYTES {
        return;
    }
    let before = out.len();
    match dom.node_kind(node) {
        NodeKind::Text(text) => {
            let trimmed = collapse_ws(text);
            if !trimmed.is_empty() {
                push_mapped_symbol(&trimmed, false, out);
            }
        }
        NodeKind::Other => {}
        NodeKind::Document => {
            for child in dom.children(node) {
                render_node_tex(dom, child, depth + 1, max_depth, budget, out);
            }
        }
        NodeKind::Element(tag) => {
            let local = math_local(tag).to_ascii_lowercase();
            match local.as_str() {
                "annotation" | "annotation-xml" | "script" | "style" | "none" | "maligngroup"
                | "malignmark" => {}
                "semantics" | "maction" => {
                    if let Some(first) = element_children(dom, node).into_iter().next() {
                        render_node_tex(dom, first, depth + 1, max_depth, budget, out);
                    }
                }
                "mi" => {
                    let raw = collapse_ws(&collect_plain_text(dom, node, max_depth - depth));
                    if raw.is_empty() {
                        return;
                    }
                    let variant = dom
                        .attribute(node, "mathvariant")
                        .unwrap_or_default()
                        .trim();
                    if variant.eq_ignore_ascii_case("normal")
                        && raw.chars().count() > 1
                        && raw.chars().all(|c| c.is_ascii_alphabetic())
                    {
                        let _ = write!(out, "\\mathrm{{{raw}}}");
                    } else if variant.eq_ignore_ascii_case("bold") {
                        let _ = write!(out, "\\mathbf{{{raw}}}");
                    } else if variant.eq_ignore_ascii_case("double-struck") {
                        let _ = write!(out, "\\mathbb{{{raw}}}");
                    } else if variant.eq_ignore_ascii_case("script") {
                        let _ = write!(out, "\\mathcal{{{raw}}}");
                    } else {
                        push_mapped_symbol(&raw, true, out);
                    }
                }
                "mn" => {
                    let raw = collapse_ws(&collect_plain_text(dom, node, max_depth - depth));
                    if !raw.is_empty() {
                        if needs_token_space(out, &raw) {
                            out.push(' ');
                        }
                        out.push_str(&raw);
                    }
                }
                "mo" => {
                    let raw = collapse_ws(&collect_plain_text(dom, node, max_depth - depth));
                    if !raw.is_empty() {
                        push_mapped_symbol(&raw, false, out);
                    }
                }
                "mtext" | "ms" => {
                    let raw = collapse_ws(&collect_plain_text(dom, node, max_depth - depth));
                    if !raw.is_empty() {
                        out.push_str("\\text{");
                        for ch in raw.chars() {
                            match ch {
                                '%' => out.push_str("\\%"),
                                '{' => out.push_str("\\{"),
                                '}' => out.push_str("\\}"),
                                '$' => out.push_str("\\$"),
                                _ => out.push(ch),
                            }
                        }
                        out.push('}');
                    }
                }
                "mspace" => {
                    if !out.is_empty() && !out.ends_with(' ') {
                        out.push(' ');
                    }
                }
                "mfrac" => {
                    let kids = element_children(dom, node);
                    if kids.len() >= 2 {
                        let num =
                            render_child_to_string(dom, kids[0], depth + 1, max_depth, budget);
                        let den =
                            render_child_to_string(dom, kids[1], depth + 1, max_depth, budget);
                        let _ = write!(out, "\\frac{{{num}}}{{{den}}}");
                    } else {
                        for child in kids {
                            render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                        }
                    }
                }
                "msqrt" => {
                    let mut inner = String::new();
                    for child in dom.children(node) {
                        render_node_tex(dom, child, depth + 1, max_depth, budget, &mut inner);
                    }
                    let _ = write!(out, "\\sqrt{{{}}}", inner.trim());
                }
                "mroot" => {
                    let kids = element_children(dom, node);
                    if kids.len() >= 2 {
                        let base =
                            render_child_to_string(dom, kids[0], depth + 1, max_depth, budget);
                        let idx =
                            render_child_to_string(dom, kids[1], depth + 1, max_depth, budget);
                        let _ = write!(out, "\\sqrt[{idx}]{{{base}}}");
                    } else {
                        for child in kids {
                            render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                        }
                    }
                }
                "msub" => {
                    let kids = element_children(dom, node);
                    if kids.len() >= 2 {
                        let base =
                            render_child_to_string(dom, kids[0], depth + 1, max_depth, budget);
                        let sub =
                            render_child_to_string(dom, kids[1], depth + 1, max_depth, budget);
                        let _ = write!(out, "{{{base}}}_{{{sub}}}");
                    } else {
                        for child in kids {
                            render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                        }
                    }
                }
                "msup" => {
                    let kids = element_children(dom, node);
                    if kids.len() >= 2 {
                        let base =
                            render_child_to_string(dom, kids[0], depth + 1, max_depth, budget);
                        let sup =
                            render_child_to_string(dom, kids[1], depth + 1, max_depth, budget);
                        let _ = write!(out, "{{{base}}}^{{{sup}}}");
                    } else {
                        for child in kids {
                            render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                        }
                    }
                }
                "msubsup" => {
                    let kids = element_children(dom, node);
                    if kids.len() >= 3 {
                        let base =
                            render_child_to_string(dom, kids[0], depth + 1, max_depth, budget);
                        let sub =
                            render_child_to_string(dom, kids[1], depth + 1, max_depth, budget);
                        let sup =
                            render_child_to_string(dom, kids[2], depth + 1, max_depth, budget);
                        let _ = write!(out, "{{{base}}}_{{{sub}}}^{{{sup}}}");
                    } else {
                        for child in kids {
                            render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                        }
                    }
                }
                "mover" => {
                    let kids = element_children(dom, node);
                    if kids.len() >= 2 {
                        let base =
                            render_child_to_string(dom, kids[0], depth + 1, max_depth, budget);
                        let over_raw =
                            collapse_ws(&collect_plain_text(dom, kids[1], max_depth - depth));
                        match over_raw.as_str() {
                            "¯" | "‾" | "―" | "—" | "-" | "\u{0304}" | "\u{0305}" => {
                                let _ = write!(out, "\\overline{{{base}}}");
                            }
                            "^" | "ˆ" | "\u{0302}" => {
                                let _ = write!(out, "\\hat{{{base}}}");
                            }
                            "~" | "˜" | "\u{0303}" => {
                                let _ = write!(out, "\\tilde{{{base}}}");
                            }
                            "→" | "\u{20D7}" => {
                                let _ = write!(out, "\\vec{{{base}}}");
                            }
                            "˙" | "." | "\u{0307}" => {
                                let _ = write!(out, "\\dot{{{base}}}");
                            }
                            "¨" | "\u{0308}" => {
                                let _ = write!(out, "\\ddot{{{base}}}");
                            }
                            _ => {
                                let over = render_child_to_string(
                                    dom,
                                    kids[1],
                                    depth + 1,
                                    max_depth,
                                    budget,
                                );
                                let _ = write!(out, "\\overset{{{over}}}{{{base}}}");
                            }
                        }
                    } else {
                        for child in kids {
                            render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                        }
                    }
                }
                "munder" => {
                    let kids = element_children(dom, node);
                    if kids.len() >= 2 {
                        let base =
                            render_child_to_string(dom, kids[0], depth + 1, max_depth, budget);
                        let under =
                            render_child_to_string(dom, kids[1], depth + 1, max_depth, budget);
                        if is_big_operator(&base) {
                            let _ = write!(out, "{base}_{{{under}}}");
                        } else {
                            let _ = write!(out, "\\underset{{{under}}}{{{base}}}");
                        }
                    } else {
                        for child in kids {
                            render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                        }
                    }
                }
                "munderover" => {
                    let kids = element_children(dom, node);
                    if kids.len() >= 3 {
                        let base =
                            render_child_to_string(dom, kids[0], depth + 1, max_depth, budget);
                        let under =
                            render_child_to_string(dom, kids[1], depth + 1, max_depth, budget);
                        let over =
                            render_child_to_string(dom, kids[2], depth + 1, max_depth, budget);
                        if is_big_operator(&base) {
                            let _ = write!(out, "{base}_{{{under}}}^{{{over}}}");
                        } else {
                            let _ = write!(
                                out,
                                "\\underset{{{under}}}{{\\overset{{{over}}}{{{base}}}}}"
                            );
                        }
                    } else {
                        for child in kids {
                            render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                        }
                    }
                }
                "mfenced" => {
                    let open = dom.attribute(node, "open").unwrap_or("(");
                    let close = dom.attribute(node, "close").unwrap_or(")");
                    let seps: Vec<char> = dom
                        .attribute(node, "separators")
                        .unwrap_or(",")
                        .chars()
                        .filter(|c| !c.is_whitespace())
                        .collect();
                    push_fence(open, true, out);
                    let kids = element_children(dom, node);
                    for (idx, child) in kids.into_iter().enumerate() {
                        if idx > 0 {
                            let sep = seps
                                .get(idx - 1)
                                .or_else(|| seps.last())
                                .copied()
                                .unwrap_or(',');
                            out.push(sep);
                        }
                        render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                    }
                    push_fence(close, false, out);
                }
                "mtable" => {
                    let mut rows: Vec<Vec<String>> = Vec::new();
                    let mut max_cols = 0usize;
                    for child in element_children(dom, node) {
                        let child_local = match dom.node_kind(child) {
                            NodeKind::Element(t) => math_local(t).to_ascii_lowercase(),
                            _ => continue,
                        };
                        if matches!(child_local.as_str(), "mtr" | "mlabeledtr") {
                            let mut cells = Vec::new();
                            let td_kids = element_children(dom, child);
                            let skip =
                                usize::from(child_local == "mlabeledtr" && td_kids.len() > 1);
                            for td in td_kids.into_iter().skip(skip) {
                                cells.push(render_child_to_string(
                                    dom,
                                    td,
                                    depth + 2,
                                    max_depth,
                                    budget,
                                ));
                            }
                            max_cols = max_cols.max(cells.len());
                            if !cells.is_empty() {
                                rows.push(cells);
                            }
                        }
                    }
                    if !rows.is_empty() {
                        let align_spec = "l".repeat(max_cols.max(1));
                        let _ = write!(out, "\\begin{{array}}{{{align_spec}}}");
                        for (r_idx, row) in rows.iter().enumerate() {
                            if r_idx > 0 {
                                out.push_str("\\\\ ");
                            }
                            for (c_idx, cell) in row.iter().enumerate() {
                                if c_idx > 0 {
                                    out.push_str(" & ");
                                }
                                out.push_str(cell);
                            }
                        }
                        out.push_str("\\end{array}");
                    }
                }
                "mmultiscripts" => {
                    let kids = element_children(dom, node);
                    if let Some((&base, rest)) = kids.split_first() {
                        let base_s =
                            render_child_to_string(dom, base, depth + 1, max_depth, budget);
                        let mut post_sub = String::new();
                        let mut post_sup = String::new();
                        let mut pre_sub = String::new();
                        let mut pre_sup = String::new();
                        let mut in_pre = false;
                        let mut idx = 0usize;
                        while idx < rest.len() {
                            let is_pre_marker = matches!(
                                dom.node_kind(rest[idx]),
                                NodeKind::Element(t) if math_local(t).eq_ignore_ascii_case("mprescripts")
                            );
                            if is_pre_marker {
                                in_pre = true;
                                idx += 1;
                                continue;
                            }
                            let s = render_child_to_string(
                                dom,
                                rest[idx],
                                depth + 1,
                                max_depth,
                                budget,
                            );
                            let p = rest
                                .get(idx + 1)
                                .map(|&n| {
                                    render_child_to_string(dom, n, depth + 1, max_depth, budget)
                                })
                                .unwrap_or_default();
                            if in_pre {
                                pre_sub.push_str(&s);
                                pre_sup.push_str(&p);
                            } else {
                                post_sub.push_str(&s);
                                post_sup.push_str(&p);
                            }
                            idx += 2;
                        }
                        if !pre_sub.is_empty() || !pre_sup.is_empty() {
                            out.push_str("{}");
                            if !pre_sub.is_empty() {
                                let _ = write!(out, "_{{{pre_sub}}}");
                            }
                            if !pre_sup.is_empty() {
                                let _ = write!(out, "^{{{pre_sup}}}");
                            }
                        }
                        let _ = write!(out, "{{{base_s}}}");
                        if !post_sub.is_empty() {
                            let _ = write!(out, "_{{{post_sub}}}");
                        }
                        if !post_sup.is_empty() {
                            let _ = write!(out, "^{{{post_sup}}}");
                        }
                    }
                }
                _ => {
                    for child in dom.children(node) {
                        render_node_tex(dom, child, depth + 1, max_depth, budget, out);
                    }
                }
            }
        }
    }
    budget.note_bytes(out.len().saturating_sub(before));
}

fn collapse_ws(text: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            space = true;
        } else {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.push(ch);
        }
    }
    out
}

fn is_big_operator(s: &str) -> bool {
    matches!(
        s.trim(),
        "\\sum" | "\\prod" | "\\int" | "\\oint" | "\\bigcup" | "\\bigcap" | "\\lim" | "lim"
    )
}

fn push_fence(delim: &str, open: bool, out: &mut String) {
    let d = delim.trim();
    if d.is_empty() {
        return;
    }
    let kw = if open { "\\left" } else { "\\right" };
    match d {
        "{" => {
            out.push_str(kw);
            out.push_str("\\{");
        }
        "}" => {
            out.push_str(kw);
            out.push_str("\\}");
        }
        "(" | ")" | "[" | "]" | "|" => {
            out.push_str(kw);
            out.push_str(d);
        }
        _ => out.push_str(d),
    }
}

fn needs_token_space(out: &str, next: &str) -> bool {
    let Some(first) = next.chars().next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    // Avoid gluing an ASCII letter onto a trailing LaTeX command like `\alpha`.
    let bytes = out.as_bytes();
    if bytes.last().is_none_or(|b| !b.is_ascii_alphabetic()) {
        return false;
    }
    let mut i = bytes.len();
    while i > 0 && bytes[i - 1].is_ascii_alphabetic() {
        i -= 1;
    }
    i > 0 && bytes[i - 1] == b'\\'
}

fn push_mapped_symbol(raw: &str, is_ident: bool, out: &mut String) {
    let mapped = match raw {
        "α" => Some("\\alpha"),
        "β" => Some("\\beta"),
        "γ" => Some("\\gamma"),
        "δ" => Some("\\delta"),
        "ε" => Some("\\varepsilon"),
        "ϵ" => Some("\\epsilon"),
        "ζ" => Some("\\zeta"),
        "η" => Some("\\eta"),
        "θ" => Some("\\theta"),
        "ϑ" => Some("\\vartheta"),
        "ι" => Some("\\iota"),
        "κ" => Some("\\kappa"),
        "λ" => Some("\\lambda"),
        "μ" => Some("\\mu"),
        "ν" => Some("\\nu"),
        "ξ" => Some("\\xi"),
        "π" => Some("\\pi"),
        "ρ" => Some("\\rho"),
        "σ" => Some("\\sigma"),
        "ς" => Some("\\varsigma"),
        "τ" => Some("\\tau"),
        "υ" => Some("\\upsilon"),
        "φ" => Some("\\varphi"),
        "ϕ" => Some("\\phi"),
        "χ" => Some("\\chi"),
        "ψ" => Some("\\psi"),
        "ω" => Some("\\omega"),
        "Γ" => Some("\\Gamma"),
        "Δ" => Some("\\Delta"),
        "Θ" => Some("\\Theta"),
        "Λ" => Some("\\Lambda"),
        "Ξ" => Some("\\Xi"),
        "Π" => Some("\\Pi"),
        "Σ" => Some("\\Sigma"),
        "Φ" => Some("\\Phi"),
        "Ψ" => Some("\\Psi"),
        "Ω" => Some("\\Omega"),
        "±" => Some("\\pm"),
        "∓" => Some("\\mp"),
        "÷" => Some("\\div"),
        "·" | "⋅" => Some("\\cdot"),
        "≤" | "⩽" => Some("\\le"),
        "≥" | "⩾" => Some("\\ge"),
        "≠" => Some("\\ne"),
        "≈" => Some("\\approx"),
        "≡" => Some("\\equiv"),
        "∼" => Some("\\sim"),
        "≃" => Some("\\simeq"),
        "≅" => Some("\\cong"),
        "∝" => Some("\\propto"),
        "∞" => Some("\\infty"),
        "∂" => Some("\\partial"),
        "∇" => Some("\\nabla"),
        "∑" => Some("\\sum"),
        "∏" => Some("\\prod"),
        "∫" => Some("\\int"),
        "∮" => Some("\\oint"),
        "→" => Some("\\to"),
        "←" => Some("\\leftarrow"),
        "↔" => Some("\\leftrightarrow"),
        "⇒" => Some("\\Rightarrow"),
        "⇐" => Some("\\Leftarrow"),
        "⇔" => Some("\\Leftrightarrow"),
        "∈" => Some("\\in"),
        "∉" => Some("\\notin"),
        "⊂" => Some("\\subset"),
        "⊆" => Some("\\subseteq"),
        "⊃" => Some("\\supset"),
        "⊇" => Some("\\supseteq"),
        "∪" => Some("\\cup"),
        "∩" => Some("\\cap"),
        "∀" => Some("\\forall"),
        "∃" => Some("\\exists"),
        "∅" => Some("\\emptyset"),
        "ℏ" => Some("\\hbar"),
        "…" | "⋯" => Some("\\cdots"),
        "°" => Some("^\\circ"),
        "−" | "–" => Some("-"),
        "%" => Some("\\%"),
        "{" if !is_ident => Some("\\{"),
        "}" if !is_ident => Some("\\}"),
        _ => None,
    };
    if let Some(cmd) = mapped {
        if needs_token_space(out, cmd) {
            out.push(' ');
        }
        out.push_str(cmd);
        return;
    }
    if needs_token_space(out, raw) {
        out.push(' ');
    }
    for ch in raw.chars() {
        match ch {
            '−' => out.push('-'),
            '$' => out.push_str("\\$"),
            '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{2064}' => {} // invisible MathML operators
            _ => out.push(ch),
        }
    }
}

enum Task<Id, Children> {
    Node(Id, usize),
    Sibling(Children, usize),
    Close(String),
}

pub(crate) fn render<D: Dom + ?Sized>(dom: &D, root: D::NodeId, max_depth: usize) -> String {
    let mut output = String::new();
    let mut tasks = vec![Task::Node(root, 0)];
    while let Some(task) = tasks.pop() {
        match task {
            Task::Close(tag) => {
                output.push_str("</");
                output.push_str(&tag);
                output.push('>');
            }
            Task::Sibling(mut children, depth) => {
                if let Some(node) = Iterator::next(&mut children) {
                    tasks.push(Task::Sibling(children, depth));
                    tasks.push(Task::Node(node, depth));
                }
            }
            Task::Node(node, depth) => {
                if depth >= max_depth {
                    continue;
                }
                match dom.node_kind(node) {
                    NodeKind::Text(text) => escape(text, &mut output, true),
                    NodeKind::Element(tag)
                        if matches!(
                            math_local(tag),
                            "annotation" | "annotation-xml" | "script" | "style"
                        ) => {}
                    NodeKind::Element(tag)
                        if matches!(math_local(tag), "semantics" | "maction") =>
                    {
                        if math_local(tag) == "maction" {
                            output.push_str("<mrow>");
                            tasks.push(Task::Close("mrow".to_owned()));
                        }
                        for id in dom.children(node) {
                            if matches!(dom.node_kind(id), NodeKind::Element(_)) {
                                tasks.push(Task::Node(id, depth + 1));
                                break;
                            }
                        }
                    }
                    NodeKind::Element(tag) => {
                        let local = math_local(tag);
                        let tag = if allowed_tag(local) { local } else { "mrow" };
                        output.push('<');
                        output.push_str(tag);
                        for name in ATTRIBUTES {
                            if let Some(value) = dom.attribute(node, name) {
                                output.push(' ');
                                output.push_str(name);
                                output.push_str("=\"");
                                escape(value, &mut output, false);
                                output.push('"');
                            }
                        }
                        output.push('>');
                        tasks.push(Task::Close(tag.to_owned()));
                        tasks.push(Task::Sibling(dom.children(node), depth + 1));
                    }
                    NodeKind::Document => {
                        tasks.push(Task::Sibling(dom.children(node), depth + 1));
                    }
                    NodeKind::Other => {}
                }
            }
        }
    }
    output
}

fn allowed_tag(tag: &str) -> bool {
    matches!(
        tag,
        "math"
            | "mi"
            | "mn"
            | "mo"
            | "mtext"
            | "ms"
            | "mspace"
            | "mrow"
            | "mfrac"
            | "msqrt"
            | "mroot"
            | "mstyle"
            | "merror"
            | "mpadded"
            | "mphantom"
            | "mfenced"
            | "menclose"
            | "msub"
            | "msup"
            | "msubsup"
            | "munder"
            | "mover"
            | "munderover"
            | "mmultiscripts"
            | "mprescripts"
            | "none"
            | "mtable"
            | "mtr"
            | "mlabeledtr"
            | "mtd"
            | "maligngroup"
            | "malignmark"
    )
}

const ATTRIBUTES: &[&str] = &[
    "display",
    "mathvariant",
    "displaystyle",
    "scriptlevel",
    "linethickness",
    "bevelled",
    "open",
    "close",
    "separators",
    "notation",
    "accent",
    "accentunder",
    "stretchy",
    "symmetric",
    "largeop",
    "movablelimits",
    "form",
    "fence",
    "separator",
    "rowspan",
    "columnspan",
    "rowalign",
    "columnalign",
    "rowlines",
    "columnlines",
    "lquote",
    "rquote",
];

fn escape(text: &str, output: &mut String, markdown_text: bool) {
    for ch in text.chars() {
        match ch {
            '\\' | '*' | '_' | '`' | '~' | '[' | ']' | '$' if markdown_text => {
                write!(output, "&#{};", ch as u32).expect("writing to String");
            }
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\n' | '\r' | '\t' => output.push(' '),
            _ => output.push(ch),
        }
    }
}
